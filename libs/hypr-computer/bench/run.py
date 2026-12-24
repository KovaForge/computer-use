#!/usr/bin/env python3
"""Run the hypr-computer benchmark with Claude Code in headless mode.

The agent gets *only* the hypr-computer MCP tools (no shell, no file tools),
connected to the target machine over SSH, or locally with --host local.
For every task: start the bench's web server on the target and switch to a spare
workspace, let the agent work, check what it left behind, then close its windows.

    python3 bench/run.py --host my-linux-box --label baseline
    python3 bench/run.py --host my-linux-box --sync . --label my-branch
    python3 bench/run.py --host my-linux-box --setup-only   # no agent, checks fixtures
    python3 bench/run.py --host my-linux-box --target rust --sync . --label rust   # the Rust daemon
    python3 bench/run.py --host my-linux-box --without batch,wait_for --label v08-core

Results go to bench/results/<timestamp>-<label>.jsonl (+ raw transcripts).
Uses your Claude Code login, so runs count against your plan's usage.
"""
from __future__ import annotations

import argparse
import json
import os
import random
import shlex
import subprocess
import sys
import tempfile
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from tasks import (BENCH, DESKTOP_PREP, DESKTOP_TEARDOWN, FIXTURES, GENERIC_SYSTEM_PROMPT,  # noqa: E402
                   NEUTRAL_SYSTEM_PROMPT, PORT, SESSION, STOP_FIXTURES, SYSTEM_PROMPT, URL, make_tasks)

HERE = Path(__file__).parent
TEARDOWN = STOP_FIXTURES + DESKTOP_TEARDOWN
DEFAULT_SERVER = "~/.local/share/hypr-computer/server.py"


def remote(host: str, script: str, timeout: int = 120) -> subprocess.CompletedProcess:
    cmd = ["bash", "-s"] if host == "local" else ["ssh", "-o", "BatchMode=yes", host, "bash -s"]
    return subprocess.run(cmd, input=SESSION + script, capture_output=True, text=True, timeout=timeout)


V08_FILES = ("server.py", "server.py.lock", "wl_input.py", "atspi_helper.py")
V08_TAG = "v0.8.0"


def sync_server(host: str, src: Path, label: str) -> str:
    dest = f"{BENCH}/server-{label}"
    with tempfile.TemporaryDirectory() as tmp:
        if not (src / "server.py").exists():
            # v1.0 deleted the Python server: the v0.8 baseline comes from its tag.
            tree = subprocess.run(["git", "-C", str(src), "archive", V08_TAG, *V08_FILES],
                                  capture_output=True, check=True).stdout
            subprocess.run(["tar", "x", "-C", tmp], input=tree, check=True)
            src = Path(tmp)
        files = [str(src / f) for f in V08_FILES if (src / f).exists()]
        if host == "local":
            subprocess.run(["mkdir", "-p", dest], check=True)
            subprocess.run(["cp", *files, dest], check=True)
        else:
            subprocess.run(["ssh", "-o", "BatchMode=yes", host, f"mkdir -p {dest}"], check=True)
            subprocess.run(["scp", "-q", "-o", "BatchMode=yes", *files, f"{host}:{dest}/"], check=True)
    warm = remote(host, f"uv run --quiet --script {dest}/server.py --version", timeout=600)
    if warm.returncode != 0:
        raise SystemExit(f"{dest}/server.py does not start:\n{warm.stderr}")
    return f"{dest}/server.py"


SESSION_ENV = ("export XDG_RUNTIME_DIR=/run/user/$(id -u); "
               "export WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-$(ls $XDG_RUNTIME_DIR | grep -m1 '^wayland-[0-9]*$')}; "
               "export HYPRLAND_INSTANCE_SIGNATURE=$(ls -t $XDG_RUNTIME_DIR/hypr | head -1); ")


def mcp_config(host: str, server: str, name: str, command: str | None, record_dir: str | None,
               env: str = "") -> str:
    browser = f"chromium --user-data-dir={BENCH}/chrome --no-first-run --no-default-browser-check"
    record = f" HYPR_COMPUTER_RECORD_DIR={shlex.quote(record_dir)}" if record_dir else ""
    run = (SESSION_ENV + env + f"export HYPR_COMPUTER_WORKSPACE=user HYPR_COMPUTER_BROWSER={shlex.quote(browser)}"
           f"{record}; exec " + (command or f"uv run --quiet --script {server}"))
    if host == "local":
        entry = {"command": "bash", "args": ["-lc", run]}
    else:
        entry = {"command": "ssh", "args": ["-o", "BatchMode=yes", host, "bash -c " + shlex.quote(run)]}
    f = tempfile.NamedTemporaryFile("w", suffix=".json", delete=False)
    json.dump({"mcpServers": {name: entry}}, f)
    f.close()
    return f.name


RUST_BINS = ("hypr-computer-daemon", "hypr-computer-shim", "hypr-computer", "hypr-computer-screen")
DAEMON_SOCKET = "$XDG_RUNTIME_DIR/hypr-computer/daemon.sock"
ANSWERS = f"python3 -c 'import socket,sys;socket.socket(socket.AF_UNIX).connect(sys.argv[1])' {DAEMON_SOCKET} 2>/dev/null"


def action_log(root: str) -> str:
    return f"{root}/state/hypr-computer/log"


DIRS = ("home", "data", "state", "config", "cache", "rt")
SAME_PATH = "python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))'"


def env_for(root: str) -> str:
    """Shell that points the daemon's and the shim's HOME and every XDG dir, the runtime dir too, at `root`
    and takes the desktop away, then aborts (exit 3) if the socket they would use resolves to the user's own,
    in /run/user/<uid>. The bench's daemon and agents never use the user's runtime dir, so never their daemon."""
    sock = "hypr-computer/daemon.sock"
    return (f"REAL_RT=/run/user/$(id -u)\n"
            f"export HOME={root}/home XDG_DATA_HOME={root}/data XDG_STATE_HOME={root}/state "
            f"XDG_CONFIG_HOME={root}/config XDG_CACHE_HOME={root}/cache XDG_RUNTIME_DIR={root}/rt\n"
            "unset WAYLAND_DISPLAY HYPRLAND_INSTANCE_SIGNATURE\n"
            f'[ "$({SAME_PATH} "$XDG_RUNTIME_DIR/{sock}")" != "$({SAME_PATH} "$REAL_RT/{sock}")" ] || '
            f'{{ echo "the socket to use, $XDG_RUNTIME_DIR/{sock}, is the user\'s own" >&2; exit 3; }}\n')


def make_root(host: str, root: str) -> None:
    r = remote(host, f"mkdir -p {' '.join(f'{root}/{d}' for d in DIRS)}; chmod 700 {root}/rt")
    if r.returncode != 0:
        raise SystemExit(f"couldn't create {root} on the target:\n{r.stderr}")


def stop_daemon(host: str, root: str) -> None:
    """Ends the daemon of `root`, if one runs, and removes its socket dir, so the next start is clean."""
    r = remote(host, f"""
if [ -f {root}/daemon.pid ]; then
  p=$(cat {root}/daemon.pid)
  kill $p 2>/dev/null || true
  for i in $(seq 1 50); do kill -0 $p 2>/dev/null || break; sleep 0.1; done
  kill -9 $p 2>/dev/null || true
  rm -f {root}/daemon.pid
fi
rm -rf {root}/rt/hypr-computer
""")
    if r.returncode != 0:
        raise SystemExit(f"couldn't stop the daemon of {root}:\n{r.stderr}")


def drop_root(host: str, root: str) -> None:
    """Stops its daemon and removes the whole root. A failure stops the run: the dirs would be left behind."""
    stop_daemon(host, root)
    r = remote(host, f"rm -rf {root}; [ ! -e {root} ]")
    if r.returncode != 0:
        raise SystemExit(f"couldn't remove {root} on the target:\n{r.stderr}")


def build_rust(host: str, src: Path) -> str:
    """Copies src/rust to the target, builds it there, and returns the dir of its binaries."""
    dest = f"{BENCH}/rust-src"
    # Without -t, a copied file gets a new mtime, so cargo rebuilds it; --checksum copies only changed files.
    sync = ["rsync", "-rlp", "--checksum", "--delete", "--exclude", "/target", f"{src.resolve() / 'rust'}/"]
    if host == "local":
        subprocess.run(["mkdir", "-p", dest], check=True)
        subprocess.run([*sync, f"{dest}/"], check=True)
    else:
        subprocess.run(["ssh", "-o", "BatchMode=yes", host, f"mkdir -p {dest}"], check=True)
        subprocess.run([*sync, "-e", "ssh -o BatchMode=yes", f"{host}:{dest}/"], check=True)
    print("building the Rust daemon on the target…", flush=True)
    r = remote(host, f"export PATH=$HOME/.cargo/bin:$PATH; cd {dest} && cargo build --release --locked --workspace --bins",
               timeout=3600)
    if r.returncode != 0:
        raise SystemExit(f"building {dest} on the target failed:\n{r.stderr[-3000:]}")
    return f"{dest}/target/release"


def start_daemon(host: str, bins: str, root: str, env: str) -> None:
    """Starts the daemon from `bins` under `env` (from env_for(root)), with its log and pid in `root`. It never
    has the user's runtime dir, so it can't meet or replace the daemon installed there."""
    q = shlex.quote(bins)
    r = remote(host, f"""
for b in {" ".join(RUST_BINS)}; do [ -x {q}/$b ] || {{ echo "no $b in {bins}" >&2; exit 1; }}; done
{env}
# Headless: no live view or notice on the user's desktop, which the bench never touches.
env -u WAYLAND_DISPLAY -u HYPRLAND_INSTANCE_SIGNATURE DBUS_SESSION_BUS_ADDRESS=unix:path=$B/no-bus \\
  nohup {q}/hypr-computer-daemon </dev/null >{root}/daemon.log 2>&1 & echo $! > {root}/daemon.pid
for i in $(seq 1 100); do {ANSWERS} && {{ echo started; exit 0; }}; sleep 0.1; done
cat {root}/daemon.log >&2; exit 1
""")
    if r.returncode == 3:
        raise SystemExit(f"refusing to run: {r.stderr.strip()}")
    if r.returncode != 0:
        raise SystemExit(f"the Rust daemon didn't start:\n{r.stderr}")


def clock_offset(host: str) -> float:
    """How far the target's clock is ahead of this one's, to within the SSH connection's one-way latency."""
    if host == "local":
        return 0.0
    return float(remote(host, "python3 -c 'import time;print(time.time())'").stdout.split()[-1]) - time.time()


def log_files(host: str, root: str) -> set[str]:
    return set(remote(host, f"ls {action_log(root)} 2>/dev/null | grep '[.]jsonl$' || true").stdout.split())


def new_log(host: str, root: str, before: set[str]) -> str:
    """The action log of the sessions that started since `before` was listed: the agent's own."""
    names = sorted(log_files(host, root) - before)
    if not names:
        return ""
    return remote(host, f"cd {action_log(root)} && cat " + " ".join(shlex.quote(n) for n in names)).stdout


def rust_server_time(log_jsonl: str, result_at: list[float], offset: float) -> dict:
    """Each call's time from reaching the daemon (the action log's `time`, on the target's clock, `offset`
    seconds ahead) to its result reaching the bench (`result_at`, on this clock), summed. It includes
    the trip back to the bench. Unknown when the log and the results don't pair up."""
    calls = [json.loads(line) for line in log_jsonl.splitlines() if line.strip()]
    if not calls or len(calls) != len(result_at):
        return {"server_ms": None, "log_calls": len(calls)}
    came = sorted(datetime.strptime(c["time"], "%Y-%m-%dT%H:%M:%S.%fZ").replace(tzinfo=timezone.utc).timestamp()
                  for c in calls)
    spent = sum(done - (start - offset) for start, done in zip(came, sorted(result_at)))
    return {"server_ms": round(spent * 1000), "log_calls": len(calls)}


def system_prompt(target: str, server_name: str, prompt: str) -> str:
    """The Rust agent always gets the neutral prompt; v0.8 gets it with prompt="neutral", else its own."""
    if target == "rust" or prompt == "neutral":
        return NEUTRAL_SYSTEM_PROMPT
    return SYSTEM_PROMPT if server_name == "hypr-computer" else GENERIC_SYSTEM_PROMPT


def agent_command(prompt: str, cfg: str, name: str, system_prompt: str, max_turns: int,
                  model: str | None, without: list[str]) -> list[str]:
    cmd = ["claude", "-p", prompt,
           "--tools", "",
           "--strict-mcp-config", "--mcp-config", cfg,
           "--allowedTools", f"mcp__{name}",
           "--append-system-prompt", system_prompt,
           "--output-format", "stream-json", "--verbose",
           "--no-session-persistence",
           "--max-turns", str(max_turns)]
    if without:
        cmd += ["--disallowedTools", *(f"mcp__{name}__{tool}" for tool in without)]
    if model:
        cmd += ["--model", model]
    return cmd


def run_agent(cmd: list[str], transcript: Path, timeout: int) -> dict:
    t0 = last = time.monotonic()
    tools: dict[str, int] = {}
    images = 0
    tool_errors = 0
    tool_s = 0.0
    result_at: list[float] = []
    info: dict = {"model": None, "result": None}
    with transcript.open("w") as log:
        proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        try:
            for line in proc.stdout:
                now, since = time.monotonic(), time.monotonic() - last
                last = now
                log.write(line)
                try:
                    ev = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if ev.get("type") == "system" and ev.get("subtype") == "init":
                    info["model"] = ev.get("model")
                elif ev.get("type") == "assistant":
                    for block in ev.get("message", {}).get("content", []):
                        if block.get("type") == "tool_use":
                            name = block["name"].split("__")[-1]
                            tools[name] = tools.get(name, 0) + 1
                elif ev.get("type") == "user":
                    blocks = [b for b in ev.get("message", {}).get("content", []) if isinstance(b, dict)]
                    if any(b.get("type") == "tool_result" for b in blocks):
                        tool_s += since
                    for block in blocks:
                        if block.get("type") == "tool_result":
                            result_at.append(time.time())
                            tool_errors += bool(block.get("is_error"))
                            content = block.get("content")
                            if isinstance(content, list):
                                images += sum(1 for c in content if c.get("type") == "image")
                elif ev.get("type") == "result":
                    info["result"] = ev
            proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            proc.kill()
            info["timeout"] = True
    res = info["result"] or {}
    usage = res.get("usage", {})
    api_s = res.get("duration_api_ms", 0) / 1000
    return {
        "model": info["model"],
        "agent_status": res.get("subtype", "timeout" if info.get("timeout") else "no-result"),
        "turns": res.get("num_turns"),
        "wall_s": round(time.monotonic() - t0, 1),
        "api_s": round(api_s, 1),
        "s_per_turn": round(api_s / res["num_turns"], 2) if res.get("num_turns") else None,
        "tool_s": round(tool_s, 1),
        "cost_usd": res.get("total_cost_usd"),
        "input_tokens": sum(usage.get(k, 0) or 0 for k in
                            ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens")),
        "output_tokens": usage.get("output_tokens"),
        "tool_calls": sum(tools.values()),
        "screenshots": images,
        "tool_errors": tool_errors,
        "tools": tools,
        "result_at": result_at,
    }


def server_time(host: str, record_dir: str) -> dict:
    r = remote(host, f"cat {shlex.quote(record_dir)}/steps.jsonl 2>/dev/null || true; rm -rf {shlex.quote(record_dir)}")
    return summarize_steps(r.stdout)


def summarize_steps(steps_jsonl: str) -> dict:
    timed = [s for s in map(json.loads, filter(str.strip, steps_jsonl.splitlines())) if "total_ms" in s]
    if not timed:
        return {"server_ms": None}
    return {"server_ms": round(sum(s["total_ms"] for s in timed)),
            **{k: round(sum(s[k] for s in timed)) for k in ("settle_ms", "capture_ms", "ipc_ms")}}


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", required=True, help="SSH host of the Hyprland machine, or 'local'")
    ap.add_argument("--label", default="run")
    ap.add_argument("--target", choices=("v0.8", "rust"), default="v0.8",
                    help="v0.8: server.py on the user's workspace 9; rust: the daemon, the agent on its own screen")
    ap.add_argument("--server", default=DEFAULT_SERVER, help="server.py path on the target")
    ap.add_argument("--rust-bin", help="dir on the target with the Rust binaries (" + ", ".join(RUST_BINS) + ")")
    ap.add_argument("--sync", type=Path, help="local repo dir whose server.py (v0.8; from its tag v0.8.0 once "
                    "the repo has none) is copied to the target and used, or whose rust/ (rust) is copied there "
                    "and built")
    ap.add_argument("--prompt", choices=("own", "neutral"), default="own",
                    help="v0.8's own system prompt, or the neutral one the Rust agent always gets")
    ap.add_argument("--without", default="", help="comma list of the server's tools the agent may not use, "
                    "e.g. batch,wait_for (passed as --disallowedTools mcp__<server>__<tool>)")
    ap.add_argument("--mcp-command", help="benchmark another MCP server: command run on the target, "
                    "e.g. 'env CUA_DRIVER_RS_ENABLE_WAYLAND=1 /path/cua-driver mcp'")
    ap.add_argument("--server-name", default="hypr-computer", help="MCP server name shown to the agent")
    ap.add_argument("--tasks", help="comma list of task ids (default: all)")
    ap.add_argument("--reps", type=int, default=1)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--model")
    ap.add_argument("--timeout", type=int, default=900, help="seconds per task")
    ap.add_argument("--no-record", action="store_true",
                    help="don't record steps, so no server_ms (v0.6.1 and older fail clicks while recording)")
    ap.add_argument("--setup-only", action="store_true",
                    help="no agent: set up, run each check (it must fail), do the task's end state "
                    "directly (the check must then pass), tear down")
    args = ap.parse_args()
    rust = args.target == "rust"
    if rust and not (args.rust_bin or args.sync):
        ap.error("--target rust needs --rust-bin DIR (the binaries on the target) or --sync REPO (built there)")
    without = [t for t in args.without.split(",") if t]

    server, offset, root = None, 0.0, None
    args.root, args.env = None, ""
    try:
        if rust:
            prep, teardown = FIXTURES, STOP_FIXTURES
            if not args.setup_only:  # no agent, so no daemon
                bins = args.rust_bin or build_rust(args.host, args.sync)
                args.mcp_command = f"{shlex.quote(bins)}/hypr-computer-shim"
                # Always a private HOME, XDG dirs and runtime dir: never the user's, so never their daemon.
                root = f"{BENCH}/rt-{uuid.uuid4().hex[:8]}"
                args.root, args.env = root, env_for(root)
                make_root(args.host, root)
                start_daemon(args.host, bins, root, args.env)
                offset = clock_offset(args.host)
        else:
            server = sync_server(args.host, args.sync, args.label) if args.sync else args.server
            prep, teardown = FIXTURES + DESKTOP_PREP, TEARDOWN
        prompt = system_prompt(args.target, args.server_name, args.prompt)
        return run_tasks(args, rust, without, prep, teardown, prompt, server, offset)
    finally:
        if root:
            drop_root(args.host, root)


def run_tasks(args, rust: bool, without: list[str], prep: str, teardown: str, system_prompt: str,
              server: str | None, offset: float) -> int:
    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    out_dir = HERE / "results"
    raw_dir = out_dir / "raw" / f"{stamp}-{args.label}"
    raw_dir.mkdir(parents=True, exist_ok=True)
    summary = out_dir / f"{stamp}-{args.label}.jsonl"

    rows = []
    for rep in range(args.reps):
        tasks = make_tasks(random.Random(args.seed + rep))
        if args.tasks:
            wanted = args.tasks.split(",")
            tasks = [t for t in tasks if t.id in wanted]
        for task in tasks:
            print(f"[{task.id} #{rep + 1}] setting up…", flush=True)
            r = remote(args.host, prep + task.setup)
            if r.returncode != 0:
                print(r.stdout, r.stderr)
                remote(args.host, teardown)
                raise SystemExit(f"setup failed for {task.id}")
            try:
                if args.setup_only:
                    untouched = remote(args.host, task.check).returncode == 0
                    solved = remote(args.host, task.solve + task.check)
                    stats = {"passes_untouched": untouched, "passes_solved": solved.returncode == 0}
                    ok = untouched
                    if solved.returncode != 0:
                        print(solved.stdout, solved.stderr)
                else:
                    record_dir = (None if args.no_record or rust
                                  else f"{BENCH}/rec-{stamp}-{args.label}-{task.id}-{rep + 1}")
                    cfg = mcp_config(args.host, server, args.server_name, args.mcp_command, record_dir, args.env)
                    logs = log_files(args.host, args.root) if rust else set()
                    try:
                        cmd = agent_command(task.prompt, cfg, args.server_name, system_prompt, task.max_turns,
                                            args.model, without)
                        stats = run_agent(cmd, raw_dir / f"{task.id}-{rep + 1}.jsonl", args.timeout)
                    finally:
                        os.unlink(cfg)
                    result_at = stats.pop("result_at")
                    if rust:
                        stats |= rust_server_time(new_log(args.host, args.root, logs), result_at, offset)
                    else:
                        stats |= server_time(args.host, record_dir) if record_dir else {"server_ms": None}
                    ok = remote(args.host, task.check).returncode == 0
            finally:
                down = remote(args.host, teardown)
                if down.returncode != 0:
                    raise SystemExit(f"teardown failed for {task.id}, so the next task would start among its "
                                     f"windows:\n{down.stderr}")
            row = {"task": task.id, "rep": rep + 1, "success": ok, "label": args.label, "target": args.target,
                   "without": without, "prompt": "neutral" if rust else args.prompt, **stats}
            rows.append(row)
            with summary.open("a") as f:
                f.write(json.dumps(row) + "\n")
            print(f"[{task.id} #{rep + 1}] {'PASS' if ok else 'FAIL'} {json.dumps(stats)}", flush=True)

    if args.setup_only:
        broken = sorted({r["task"] for r in rows if r["passes_untouched"]})
        unpassable = sorted({r["task"] for r in rows if not r["passes_solved"]})
        if broken:
            print(f"\nBROKEN CHECK: {', '.join(broken)} passed with no agent, so a pass proves nothing. "
                  "Fix the check in bench/tasks.py until it fails on the untouched setup.")
        if unpassable:
            print(f"\nBROKEN FIXTURE: {', '.join(unpassable)} failed even with the task done, so no agent "
                  f"can pass it. Is the bench's server on {URL} up?")
        if broken or unpassable:
            return 1
        print(f"\nall {len(rows)} checks fail on the untouched setup and pass once the task is done, as they must")

    if not args.setup_only:
        print_table(rows)
    print(f"\nresults: {summary}")
    return 0


def print_table(rows: list[dict]) -> None:
    cols = ["task", "success", "turns", "tool_calls", "screenshots", "input_tokens",
            "output_tokens", "wall_s", "s_per_turn", "tool_s", "server_ms", "cost_usd", "agent_status"]
    print("\n| " + " | ".join(cols) + " |\n|" + "---|" * len(cols))
    for r in rows:
        print("| " + " | ".join(str(r.get(c, "")) for c in cols) + " |")
    n = len(rows)
    if n:
        tot = lambda k: sum((r.get(k) or 0) for r in rows)  # noqa: E731
        server = "n/a" if any(r.get("server_ms") is None for r in rows) else f"{tot('server_ms') / 1000:.1f}s"
        print(f"\n{sum(r['success'] for r in rows)}/{n} passed · turns {tot('turns')} · "
              f"screenshots {tot('screenshots')} · input tokens {tot('input_tokens'):,} · "
              f"time {tot('wall_s'):.0f}s · {tot('api_s') / max(1, tot('turns')):.2f}s/turn in the model · "
              f"tools {tot('tool_s'):.1f}s (server {server}) · cost ${tot('cost_usd'):.2f}"
              f" · model {rows[0].get('model')}")


if __name__ == "__main__":
    raise SystemExit(main())
