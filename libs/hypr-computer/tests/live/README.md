# The live suite

The scenarios only a real machine can check (#36): a **real Claude Code** (`claude -p`, haiku) drives the real shim, daemon and screens, built in release mode from the checkout, on an Apple Silicon Linux laptop. Each scenario has a pass or fail line, and the run ends with a summary.

It never touches the machine's own desktop. Every scenario gets a throwaway dir under `/tmp` with the daemon's runtime, state, config and data dirs, a private D-Bus (its own `dbus-daemon`, with an explicit `<listen>` and no service dirs) with a fake notification service, a web server on 127.0.0.1 and 127.0.0.2, and the live-view tests' fake desktop (a host compositor inside the test and a fake Hyprland) for the views to open on and for the user's clicks and keys. Every program starts with a cleared environment, and each scenario fails if its daemon has the real `WAYLAND_DISPLAY`, `HYPRLAND_INSTANCE_SIGNATURE` or session bus, or if any of its processes is still running when it ends. Claude Code keeps only its login: it runs with your `HOME`, from an empty dir, with `--strict-mcp-config`, `--setting-sources project` (so none of your hooks or settings load) and `--no-session-persistence`.

The scenarios are the `rust/tests/tests/live_suite_*.rs` files. They are `#[ignore]`d, so `cargo test --workspace` (and CI) only builds them. Run them with the script, which needs `HC_LIVE=1` set and `--ignored` passed. Each Claude Code run costs a few cents.

## Running it

On the laptop, from a clean checkout of the commit to test:

```bash
tests/live/run.sh --out /tmp/hc-live            # the whole suite: a few minutes once built
tests/live/run.sh --out /tmp/hc-live click stop # only the scenarios whose names contain these words
```

It needs Linux, `cargo`, `dbus-daemon`, `git`, a Chromium-family browser on `PATH`, and Claude Code, logged in (`claude` on `PATH`, a mise shim resolved, or `HC_LIVE_CLAUDE=/path/to/claude`). It builds with `cargo build --release --locked` into `$CARGO_TARGET_DIR` (default `rust/target`). It prints one line per scenario (`pass`, `fail`, or `missing` for one that never reported) and writes, in the `--out` dir:

- `results`: those lines;
- `summary`: `key=value` lines: `commit`, `clean` (no local changes), `filtered` (some scenarios left out), `result` (`pass` only if every scenario ran and passed), the counts, the Hyprland and Claude Code versions, the model, the architecture and kernel, and `machine` (`HC_LIVE_MACHINE`, optional);
- `live_suite_<file>.log`: each test binary's whole output, with each failure's reason;
- `build.log`.

It exits 0 only when `result=pass`. To look into a failure, rerun that scenario with its name as the filter; the scenario's dir is deleted when it ends, but the failure message holds Claude Code's calls and results, and the daemon's log.

Other settings: `HC_LIVE_MODEL` (default `haiku`), `HC_LIVE_CLAUDE_SECS` (how long one Claude Code run may take, default 240).

### On a laptop reached by plain SSH

Feed the commands over stdin, so nothing depends on the remote shell's quoting, and run detached so a dropped connection doesn't end the run:

```bash
ssh -o ConnectTimeout=8 -i ~/.ssh/<key> <user>@<host> 'bash -s' <<'EOF'
set -e
cd ~/hc-build && rm -rf live && git clone -q https://github.com/malik-na/hypr-computer live
cd live && git checkout -q --detach <commit>
setsid nohup tests/live/run.sh --out ~/hc-build/live-results > ~/hc-build/live-run.log 2>&1 < /dev/null &
EOF
# later
ssh ... 'tail -n 5 ~/hc-build/live-run.log; cat ~/hc-build/live-results/summary'
scp ... <user>@<host>:hc-build/live-results/summary ./summary-<label>
```

On a machine with the shared build slots, run it inside one, so it builds in the slot's cached target dir: `ssh ... 'hc-slot <commit> bash -c "../tests/live/run.sh --out /tmp/hc-live"'` (`hc-slot` runs the command from `rust/`).

### On a laptop reached by `lab exec`

`lab exec <device> "<cmd>"` runs the command as root, and the lab keeps the command's text for 12 months, so it must hold no secret. None is needed: Claude Code's login stays in the user's own files. The script drops to the login user when it starts as root (`--user NAME`, or `HC_LIVE_USER`), with `runuser -u NAME --` and a clean environment, so the build, the daemon, Claude Code and every file it makes belong to that user:

```bash
lab exec <device> "runuser -u <user> -- bash -c 'cd ~/hc-build && rm -rf live && git clone -q https://github.com/malik-na/hypr-computer live && git -C live checkout -q --detach <commit>'"
lab exec <device> "cd ~<user>/hc-build/live && setsid nohup tests/live/run.sh --user <user> --out /home/<user>/hc-build/live-results > /tmp/hc-live-run.log 2>&1 < /dev/null &"
lab exec <device> "tail -n 5 /tmp/hc-live-run.log; cat /home/<user>/hc-build/live-results/summary"
```

Copy `summary` back the same way (`cat` it) before recording it.

## The scenarios

| File | Checks |
|---|---|
| `live_suite_tools.rs` | each tool, end to end: screenshot, launch_app, move, click, scroll, drag, type, key, open_url (one Claude Code run, one test per tool) |
| `live_suite_stop.rs` | #28: `stop <agent>` refuses a working agent's calls, its screen stays, `resume <agent>` lets it go on |
| `live_suite_log.rs` | #34: the action log has every call, typed text by its length only, files the user's only; what was typed and a page's query are nowhere else |
| `live_suite_limits.rs` | #31/#32: `allow --read-only` lets the agent only look; `allow <app>` lets it start and use only that app (and no browser); `allow --sites` keeps its browser to those sites, after a redirect too, and the server of an unlisted site is never reached; each refusal tells it to ask the user |
| `live_suite_password_managers.rs` | #31: with no limits, a password manager is refused by its name, and one behind an innocent program name is never shown and is ended |
| `live_suite_profiles.rs` | #33: a login (a cookie) made in a saved profile is there in the next session that names it, and not in a session that names none |
| `live_suite_takeover.rs` | #30: a click into the agent's view on the test desktop takes over; its calls wait; Escape twice hands back and the waiting call says the user took over. The same with `hypr-computer take` and `give` |
| `live_suite_notice.rs` | #29: the agent's notice names it, says where to watch it, has OK and Stop, and stays; Stop stops it until `resume`; when the agent ends its notice says it is done |
| `live_suite_view.rs` | #27: the view opens labelled with the agent, on workspace 10, without moving the user's windows, workspace or focus, and closes when the agent ends |
| `live_suite_agents.rs` | #24: an agent killed with `kill -9` leaves no app, screen or view behind, and the daemon serves the next; two agents at once each get a screen, and each app gets only its agent's typing |
