#!/usr/bin/env python3
"""Benchmark a normal run against its replay as a saved workflow (#199, part of #192).

Each task runs twice on the Rust daemon, with Claude Code in headless mode and only its MCP tools:
phase 1 does the task and saves it with `save_workflow`; phase 2, in a fresh daemon and agent with other
values and a prompt that never mentions workflows, should find and call `run_workflow`. Phase 3 repeats
phase 2. Saving a workflow changes `run_workflow`'s description, so phase 2 rewrites the agent's prompt
cache; phase 3 is the warm replay a saved workflow gets on every later use, and the verdict judges it.
Time is judged as work time, model plus tools (`work_s`): the agent's start-up, about 4 s in every run,
is the same for a task and its replay, and no tool can shorten it.
For each phase the table shows turns, wall time, cost and pass/fail, and the warm replay against phase 1,
with phase 2's cold cost and whether the agent called `run_workflow` as columns of their own.

    python3 bench/replay.py --host my-linux-box --dry-run             # tasks, isolation, checks; no agent
    python3 bench/replay.py --host my-linux-box --dry-run --rust-bin DIR
    python3 bench/replay.py --host my-linux-box --sync . --label replay --reps 3
    python3 bench/replay.py --report bench/results/<file>.jsonl

Every task and repetition gets its own HOME and XDG dirs (under /tmp/hcb/wf-<id>, runtime dir included),
so workflows, the daemon's socket and its log are its own, and they are removed afterwards. The daemon and
the agents never see the user's runtime dir, and the run aborts if the socket it would use resolves to it.
"""
from __future__ import annotations

import argparse
import json
import re
import shlex
import sys
import uuid
from datetime import datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from run import (HERE, RUST_BINS, agent_command, build_rust, drop_root, env_for, make_root, mcp_config,  # noqa: E402
                 remote, run_agent, start_daemon, stop_daemon)
from tasks import (BENCH, FIXTURES, NEUTRAL_SYSTEM_PROMPT, STOP_FIXTURES, WorkflowCase,  # noqa: E402
                   make_workflow_cases)

def workflows_dir(root: str) -> str:
    return f"{root}/data/hypr-computer/workflows"


def saved(host: str, root: str) -> bool:
    return remote(host, f'[ -n "$(find {workflows_dir(root)} -type f 2>/dev/null | head -1)" ]').returncode == 0


def leaked(host: str, root: str, secret: str) -> bool:
    return remote(host, f"grep -rqF -- {shlex.quote(secret)} {workflows_dir(root)} 2>/dev/null").returncode == 0


def replay_outcome(transcript: Path) -> str | None:
    """How the agent's `run_workflow` calls ended: "done" if the last one's result starts "done:", else
    "handed-back" (it stopped and the agent took over, or failed); None if it never called it."""
    calls: set[str] = set()
    last = None
    for line in transcript.read_text().splitlines():
        try:
            ev = json.loads(line)
        except json.JSONDecodeError:
            continue
        content = ev.get("message", {}).get("content", [])
        for block in content if isinstance(content, list) else []:
            if not isinstance(block, dict):
                continue
            if block.get("type") == "tool_use" and block.get("name", "").split("__")[-1] == "run_workflow":
                calls.add(block["id"])
            elif block.get("type") == "tool_result" and block.get("tool_use_id") in calls:
                body = block.get("content")
                text = " ".join(c.get("text", "") for c in body if isinstance(c, dict)) if isinstance(body, list) \
                    else str(body or "")
                last = "done" if text.lstrip().startswith("done:") and not block.get("is_error") else "handed-back"
    return (last or "handed-back") if calls else None


def run_phase(args, bins: str, case: WorkflowCase, phase: int, root: str, raw: Path, rep: int) -> dict:
    task = case.first if phase == 1 else case.again  # phases 2 and 3 both replay
    prompt = task.prompt + (case.save if phase == 1 else "")
    r = remote(args.host, FIXTURES + task.setup)
    if r.returncode != 0:
        raise SystemExit(f"setup failed for {case.id} phase {phase}:\n{r.stdout}{r.stderr}")
    try:
        # A fresh daemon for each phase: nothing the first session recorded in memory reaches the second,
        # only what it saved to the workflows dir.
        start_daemon(args.host, bins, root, env_for(root))
        cfg = mcp_config(args.host, "", "hypr-computer", f"{shlex.quote(bins)}/hypr-computer-shim", None,
                         env=env_for(root))
        transcript = raw / f"{case.id}-{rep}-phase{phase}.jsonl"
        try:
            cmd = agent_command(prompt, cfg, "hypr-computer", NEUTRAL_SYSTEM_PROMPT,
                                task.max_turns + (3 if phase == 1 else 0), args.model, [])
            stats = run_agent(cmd, transcript, args.timeout)
        finally:
            Path(cfg).unlink()
        stats.pop("result_at")
        passed = remote(args.host, task.check).returncode == 0
        extra: dict = {}
        if phase == 1:
            extra["saved"] = saved(args.host, root)
            extra["secret_leaked"] = bool(case.secret) and leaked(args.host, root, case.secret)
            passed = passed and extra["saved"] and not extra["secret_leaked"]
        else:
            extra["replay"] = replay_outcome(transcript)
        tools = stats["tools"]
        return {"task": case.id, "rep": rep, "phase": phase, "success": passed, "label": args.label,
                "save_calls": tools.get("save_workflow", 0), "run_workflow_calls": tools.get("run_workflow", 0),
                **extra, **stats}
    finally:
        stop_daemon(args.host, root)
        remote(args.host, STOP_FIXTURES)


def work(row: dict) -> dict:
    """The row with `work_s`: wall time less the agent's start-up, i.e. model time plus tool time."""
    if row.get("api_s") is None or row.get("tool_s") is None:
        return row
    return {**row, "work_s": round(row["api_s"] + row["tool_s"], 1)}


def ratio(first: dict, again: dict, key: str) -> float | None:
    a, b = work(first).get(key), work(again).get(key)
    return round(b / a, 2) if a and b is not None else None


def pairs(rows: list[dict]) -> list[tuple[dict, dict | None]]:
    """Each phase 1 row with its warm replay: phase 3, or phase 2 in results from before phase 3 existed."""
    again = {(r["task"], r["rep"]): r for r in sorted(rows, key=lambda r: r["phase"]) if r["phase"] >= 2}
    return [(r, again.get((r["task"], r["rep"]))) for r in rows if r["phase"] == 1]


def cold(rows: list[dict], first: dict) -> dict:
    return next((r for r in rows if r["phase"] == 2 and (r["task"], r["rep"]) == (first["task"], first["rep"])),
                {})


def verdict(rows: list[dict], faster: float) -> list[str]:
    """What stops the workflow shipping: every replay must pass, call run_workflow, finish by itself, and
    take at most `faster` of phase 1's work time and cost. Empty when it may ship."""
    problems = []
    for first, again in pairs(rows):
        who = f"{first['task']} #{first['rep']}"
        if not first["success"]:
            problems.append(f"{who}: phase 1 failed, so there was nothing to replay")
        elif again is None:
            problems.append(f"{who}: the replay didn't run")
        else:
            if not again["success"]:
                problems.append(f"{who}: the replay failed the task")
            if not again["run_workflow_calls"]:
                problems.append(f"{who}: the replay never called run_workflow")
            elif again.get("replay") != "done":
                problems.append(f"{who}: run_workflow handed the task back to the agent")
            for key in ("work_s", "cost_usd"):
                r = ratio(first, again, key)
                if r is None or r > faster:
                    problems.append(f"{who}: {key} is {r if r is not None else 'unknown'} of phase 1's, "
                                    f"over {faster}")
    return problems


def print_report(rows: list[dict], faster: float) -> None:
    cols = ["task", "rep", "p1 pass", "p2 pass", "ran run_workflow", "replay", "turns 1>2", "wall_s 1>2",
            "cost 1>2", "turns x", "wall x", "work x", "cost x", "cold cost"]
    print("\n| " + " | ".join(cols) + " |\n|" + "---|" * len(cols))
    for first, again in pairs(rows):
        a = again or {}
        cells = [first["task"], first["rep"], first["success"], a.get("success", "-"),
                 ("yes" if a.get("run_workflow_calls") else "NO") if again else "-", a.get("replay") or "-",
                 f"{first.get('turns')}>{a.get('turns')}", f"{first.get('wall_s')}>{a.get('wall_s')}",
                 f"{first.get('cost_usd')}>{a.get('cost_usd')}"]
        cells += [ratio(first, a, k) if again else "-" for k in ("turns", "wall_s", "work_s", "cost_usd")]
        cells.append(cold(rows, first).get("cost_usd", "-"))
        print("| " + " | ".join(str(c) for c in cells) + " |")
    problems = verdict(rows, faster)
    print("\nverdict: " + ("every replay passed, ran run_workflow, finished by itself and took at most "
                           f"{faster} of phase 1's work time and cost" if not problems else
                           "NOT ready to ship:\n  " + "\n  ".join(problems)))


def run_all(args) -> int:
    if not (args.rust_bin or args.sync):
        raise SystemExit("needs --rust-bin DIR (the binaries on the target) or --sync REPO (built there)")
    bins = args.rust_bin or build_rust(args.host, args.sync)
    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    out = HERE / "results"
    raw = out / "raw" / f"{stamp}-{args.label}"
    raw.mkdir(parents=True, exist_ok=True)
    summary = out / f"{stamp}-{args.label}.jsonl"
    only = args.tasks.split(",") if args.tasks else None
    rows: list[dict] = []
    for rep in range(1, args.reps + 1):
        for case in make_workflow_cases(args.seed + rep - 1):
            if only and case.id not in only:
                continue
            root = f"{BENCH}/wf-{uuid.uuid4().hex[:8]}"
            print(f"[{case.id} #{rep}] isolated in {root}", flush=True)
            make_root(args.host, root)
            try:
                for phase in (1, 2, 3):
                    row = run_phase(args, bins, case, phase, root, raw, rep)
                    rows.append(row)
                    with summary.open("a") as f:
                        f.write(json.dumps(row) + "\n")
                    print(f"[{case.id} #{rep} phase {phase}] {'PASS' if row['success'] else 'FAIL'} "
                          f"{json.dumps({k: v for k, v in row.items() if k not in ('tools',)})}", flush=True)
                    if phase == 1 and not row["success"]:
                        print(f"[{case.id} #{rep}] phase 1 failed: no phase 2", flush=True)
                        break
            finally:
                drop_root(args.host, root)
    print_report(rows, args.clearly_faster)
    print(f"\nresults: {summary}")
    return 0


class Dry:
    """Collects the dry run's checks."""

    def __init__(self) -> None:
        self.failed: list[str] = []

    def check(self, ok: bool, what: str, detail: str = "") -> None:
        print(f"{'PASS' if ok else 'FAIL'} {what}" + (f"\n     {detail.strip()}" if detail and not ok else ""))
        if not ok:
            self.failed.append(what)


def dry_run(args) -> int:
    """The tasks, the isolation and every check, without an agent: no Claude Code, and a daemon only when
    --rust-bin is given. Each check must fail on the untouched setup, fail on the first run's values in
    phase 2, and pass once the task is done."""
    d = Dry()
    host = args.host
    cases = make_workflow_cases(args.seed)
    d.check(len(cases) == 4 and len({c.workflow for c in cases}) == 4, "four cases, each with its own workflow name")
    for c in cases:
        again = c.again.prompt
        d.check(not re.search(r"workflow|replay|reuse|saved", again, re.I),
                f"{c.id}: the phase 2 prompt names no workflow or tool")
        d.check("save_workflow" in c.first.prompt + c.save and "save_workflow" not in c.first.prompt,
                f"{c.id}: only phase 1's added request names save_workflow")
        d.check(c.first.want != c.again.want and set(c.first.pages) == set(c.again.pages),
                f"{c.id}: phase 2 has other values on the same pages")
        if c.secret:
            d.check(c.secret in c.first.prompt and c.secret not in again, f"{c.id}: the secret is only in phase 1")

    before = remote(host, 'ls -A "$HOME/.local/share/hypr-computer" 2>&1 | sort').stdout
    real = "/run/user/$(id -u)/hypr-computer/daemon.sock"
    peers = lambda: remote(host, f'ss -xn 2>/dev/null | grep -cF "{real}" || true').stdout.strip()  # noqa: E731
    peers_before = peers()
    guard = f"{BENCH}/wf-guard{uuid.uuid4().hex[:6]}"
    make_root(host, guard)
    try:
        ok = remote(host, env_for(guard) + 'echo "$XDG_RUNTIME_DIR"')
        d.check(ok.returncode == 0 and ok.stdout.strip() == f"{guard}/rt", "a private runtime dir passes the guard",
                ok.stderr)
        remote(host, f"rmdir {guard}/rt && ln -s /run/user/$(id -u) {guard}/rt")
        bad = remote(host, env_for(guard) + "echo reached")
        d.check(bad.returncode == 3 and "reached" not in bad.stdout,
                "the guard aborts when the socket would resolve to the user's own (here through a symlink)", bad.stderr)
    finally:
        remote(host, f"rm -f {guard}/rt")
        drop_root(host, guard)

    for c in cases:
        root = f"{BENCH}/wf-{uuid.uuid4().hex[:8]}"
        make_root(host, root)
        try:
            cfg = mcp_config(host, "", "hypr-computer", "hypr-computer-shim", None, env=env_for(root))
            run_line = json.loads(Path(cfg).read_text())["mcpServers"]["hypr-computer"]
            Path(cfg).unlink()
            line = " ".join(run_line["args"])
            ours = line.find(f"XDG_RUNTIME_DIR={root}/rt")
            d.check(ours > line.find("WAYLAND_DISPLAY") and "unset WAYLAND_DISPLAY" in line and f"HOME={root}/home" in line,
                    f"{c.id}: the shim runs with the isolated dirs and no desktop, after the session's own")
            mode = remote(host, f"python3 -c 'import os,sys;print(oct(os.stat(sys.argv[1]).st_mode & 0o777))' {root}/rt")
            d.check(mode.stdout.strip().endswith("700"), f"{c.id}: the isolated runtime dir is 0700", mode.stdout)
            for phase, task in ((1, c.first), (2, c.again)):
                up = remote(host, FIXTURES + task.setup)
                d.check(up.returncode == 0, f"{c.id} phase {phase}: setup", up.stderr)
                d.check(remote(host, task.check).returncode != 0, f"{c.id} phase {phase}: the check fails untouched")
                if phase == 1:
                    d.check(not saved(host, root), f"{c.id}: nothing is saved before the agent saves")
                    remote(host, f"mkdir -p {workflows_dir(root)} && echo steps > {workflows_dir(root)}/x")
                    d.check(saved(host, root), f"{c.id}: a saved file is seen")
                    if c.secret:
                        d.check(not leaked(host, root, c.secret), f"{c.id}: a clean workflow doesn't read as leaking")
                        remote(host, f"echo {shlex.quote(c.secret)} >> {workflows_dir(root)}/x")
                        d.check(leaked(host, root, c.secret), f"{c.id}: the secret in a saved file is seen")
                else:
                    remote(host, c.first.solve)
                    d.check(remote(host, task.check).returncode != 0,
                            f"{c.id} phase 2: the first run's values don't pass it")
                done = remote(host, task.solve + task.check)
                d.check(done.returncode == 0, f"{c.id} phase {phase}: the check passes once the task is done",
                        done.stdout + done.stderr)
                remote(host, STOP_FIXTURES)
            if args.rust_bin:
                start_daemon(host, args.rust_bin, root, env_for(root))
                up = remote(host, f"[ -S {root}/rt/hypr-computer/daemon.sock ]")
                d.check(up.returncode == 0, f"{c.id}: the daemon listens in the isolated runtime dir")
                stop_daemon(host, root)
                d.check(remote(host, f"[ ! -e {root}/rt/hypr-computer ]").returncode == 0,
                        f"{c.id}: stopping it leaves no socket")
        finally:
            drop_root(host, root)
            remote(host, STOP_FIXTURES)
        d.check(remote(host, f"[ ! -e {root} ]").returncode == 0, f"{c.id}: the isolated dirs are removed")

    after = remote(host, 'ls -A "$HOME/.local/share/hypr-computer" 2>&1 | sort').stdout
    d.check(peers() == peers_before, f"nothing connected to the user's own socket (its peers: {peers_before} before, "
            f"{peers()} after)")
    d.check(before == after, "the user's own hypr-computer data dir is unchanged")
    print(f"\n{'dry run failed: ' + ', '.join(d.failed) if d.failed else 'dry run passed'}")
    return 1 if d.failed else 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", help="SSH host of the Hyprland machine, or 'local'")
    ap.add_argument("--label", default="replay")
    ap.add_argument("--rust-bin", help="dir on the target with the Rust binaries (" + ", ".join(RUST_BINS) + ")")
    ap.add_argument("--sync", type=Path, help="local repo dir whose rust/ is copied to the target and built there")
    ap.add_argument("--tasks", help="comma list of task ids (form, search, terminal, signin; default: all)")
    ap.add_argument("--reps", type=int, default=1)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--model")
    ap.add_argument("--timeout", type=int, default=900, help="seconds per phase")
    ap.add_argument("--clearly-faster", type=float, default=0.5, metavar="RATIO",
                    help="the warm replay must take at most this fraction of phase 1's work time and cost (default 0.5)")
    ap.add_argument("--dry-run", action="store_true",
                    help="no agent: load the tasks, set up and tear down the isolation, run every check")
    ap.add_argument("--report", type=Path, help="print the table of a results file and stop")
    args = ap.parse_args()
    if args.report:
        print_report([json.loads(line) for line in args.report.read_text().splitlines() if line.strip()],
                     args.clearly_faster)
        return 0
    if not args.host:
        ap.error("--host is required")
    if args.dry_run:
        return dry_run(args)
    return run_all(args)


if __name__ == "__main__":
    raise SystemExit(main())
