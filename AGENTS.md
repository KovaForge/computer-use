# Agent instructions

## Setting up computer use for a user

If you're an agent asked to set up computer use on this machine:

1. **Check support.** Run `hyprctl version | head -1`. hypr-computer is tested on Hyprland 0.57.2. If `hyprctl` is missing, stop and tell the user that other compositors aren't supported. Running over SSH, with a `tty` or empty `$XDG_SESSION_TYPE`, is fine.
2. **Ask the user first.** Tell them what will be installed and wait for their OK: the prebuilt binaries in `~/.local/lib/hypr-computer`, a systemd user socket, and their agents' registrations. It uses no `sudo`. To show them the exact plan, run the command below with `--dry-run` first.
3. **Install.** Replace `<client>` with the agent you're running in: `claude`, `codex`, `opencode`, `gemini`, `antigravity` or `cursor`.
   ```bash
   curl -fsSL malik-na.github.io/hypr-computer | bash -s -- --yes --clients=<client>
   ```
4. **Read the output.** The self-check prints one PASS, WARN or FAIL line per check and ends with `hypr-computer is ready.` Each FAIL line names its fix. A WARN line doesn't stop the install.
5. **Other clients.** For VS Code, Zed, Goose, Cline or Windsurf, add the matching snippet from [Connecting your agent](docs/clients.md), with the absolute path `/home/<user>/.local/lib/hypr-computer/hypr-computer-shim`.
6. **Restart, then smoke test.** Ask the user to restart the agent. Then call `screenshot`. If you can see the screenshot, setup is done. It shows your own screen, not the user's. Tell the user they can watch it with Super+0 or `hypr-computer watch`. Don't click or type during the test unless the user asks.

## Working on the code

```bash
pytest -q tests                                                   # the benchmark's own tests (the `ci` workflow, on demand)
bash tests/e2e/update.sh                                          # install, update, the v0.8 cutover and rollback, against the binaries
python3 bench/run.py --host <machine> --setup-only                # every benchmark check must fail before an agent acts
scripts/release.sh patch                                          # release a fix: bump, run the rust and ci workflows on it, tag, publish
```

- Test the installer safely with `bash install.sh --dry-run`.
- Release with `scripts/release.sh patch` (fixes) or `minor` (features). Never tag by hand.

## Rust rewrite

The rewrite lives in [`rust/`](rust), a Cargo workspace; [docs/design.md](docs/design.md) has the design. Run the checks from `rust/`:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace       # unit tests, black-box tests of the real binaries, structure checks
```

The `rust` workflow runs all three on x86-64 and ARM64. It runs only on demand (`gh workflow run rust --ref <branch>`), at each merge batch and at the release candidate, not on pull requests. They need Linux, with pixman, GBM (EGL and GLES are loaded at run time, when there is a GPU), libxkbcommon and xkeyboard-config for the agent's screen, foot, a real app the tests run on it, and dbus-daemon, for the private session bus of the notice's tests (Debian and Ubuntu: `libpixman-1-dev libgbm-dev libxkbcommon-dev xkb-data foot fonts-dejavu-core dbus-daemon`; Arch: `pixman mesa libxkbcommon xkeyboard-config foot ttf-dejavu dbus`).

CI has no GPU, so there the screen renders with pixman. On a machine with a render node it renders with GLES; run the suites on each path there, so a change that breaks one shows (`rust/tests/spec38/renderer.rs`):

```bash
HC_TEST_RENDERER=pixman cargo test --workspace
HC_TEST_RENDERER=gles HC_REQUIRE_GPU=1 cargo test --workspace
```

Rules and what enforces them (each fails CI or `cargo test` when broken).

| Rule | Fails when broken |
|---|---|
| `domain` stays pure: no I/O, no async, no clock reads, no other workspace crate (code that needs the outside world goes in `adapters`, behind a trait in `ports`) | `architecture.rs`: `domain_depends_on_no_other_workspace_crate`, `domain_depends_only_on_pure_crates`, `domain_code_does_no_io_and_no_async` |
| No unsafe code; no `unwrap`, `expect` or `panic` outside tests; lint attributes that switch these off fail the build | `architecture.rs`: `the_workspace_lints_stay_strict`, `every_crate_uses_the_workspace_lints`, `every_crate_root_forbids_unsafe_code`, `no_code_switches_off_the_strict_lints`; the workspace lints in `rust/Cargo.toml` |
| Every tool file is registered | `architecture.rs`: `every_file_in_tools_is_a_registered_tool` |
| Black-box tests live in `rust/tests/tests/`; nothing but `lib.rs` at the `rust/tests/` root | `architecture.rs`: `test_files_sit_in_the_tests_dir` |
| Implementation PRs don't change tests; every test file matches the head of some `tests/*` branch (by content, so merge or cherry-pick as you like) | `scripts/check-tests-untouched.sh`, run by `tests-untouched.yml` and checked by `tests-untouched-selftest.yml` |
| No `#[test]`, `#[cfg(test)]` or `proptest!` in source files | `scripts/check-tests-untouched.sh` |
| Every TLA+ spec has a `<Spec>.md`, a correct config that passes, and buggy configs that fail on the property their `\* check:` header names | `specs/check.sh`, run by `tla.yml` on pushes to main |
| Code is formatted; clippy is clean | `rust.yml` (on demand, not per PR): `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` |

- **Adding a tool** is one file, one registry line and its test: write `rust/crates/tools/src/<name>.rs`, add `mod <name>;` to `rust/crates/tools/src/lib.rs` and `&<name>::<Tool>,` to `TOOLS` in `rust/crates/tools/src/registry.rs`. Tools are called only through `Registry::call`, the one guard; checks every call needs go there, not in the tool. A tool that only reads the screen, launches a program or opens a page says so with `Tool::effect` (the default is input to the app in front): the guard asks the user's limits (`Admit::allows`, `domain::limits`) about every call by it.
- **Every stateful part needs a TLA+ spec in `specs/`** that fails first on a real past bug. `check.sh` finds its checks from each buggy `.cfg`'s `\* check:` header (see `specs/README.md`).
- **The agent's screen** is `rust/crates/screen`: the compositor binary, `hypr-computer-screen`, in `src/compositor/`, and the daemon's handle on it, which implements the `Screen` traits in `ports`. The daemon reaches a screen only through those traits. It runs the screen found next to its own binary, or `$HYPR_COMPUTER_SCREEN`. The screen renders with GLES on the first render node, or in software where it can't, and says which on stderr (`src/compositor/backend.rs`; `$HYPR_COMPUTER_RENDERER` is `auto`, `gles` or `pixman`, `$HYPR_COMPUTER_RENDER_NODE` the node).
- **The agent's browser** is `rust/crates/screen/src/browser.rs`: an app on the screen like any other, started the first time `open_url` runs. It is `$HYPR_COMPUTER_BROWSER` (the daemon's), or else the first Chromium-family browser on `PATH`, with a fresh profile in the screen's own directory, so it is deleted with the screen; or, when the session's first `open_url` names one, on a saved profile the user made with `hypr-computer profile new` (`$XDG_DATA_HOME/hypr-computer/profiles/<name>`, `domain::profiles` in the owner's `owner/profiles.rs`), which it closes over DevTools at teardown so its cookies are written. The daemon drives it over its DevTools pipe (`--remote-debugging-pipe`, `devtools.rs`), never a port.
- **The live view** is the screen showing itself as a window on the user's desktop (`src/compositor/view.rs`): the screen is also a Wayland client of the desktop. It takes the desktop's seat, but it is watch-only: the user's input reaches the screen only while they have taken it over, which the daemon decides input by input (`src/compositor/user.rs`, `domain::takeover`). The daemon has the desktop place it (`ports::Desktop`) before the screen opens it. Tests put views on `support::desktop`, a fake desktop: the screen program as its compositor, and a fake Hyprland.
- **The action log** is `rust/crates/daemon/src/log.rs`: the guard hands every call, whatever became of it, to the session's log, one JSON line per call in `$XDG_STATE_HOME/hypr-computer/log/`, the user's only. A tool whose arguments can hold a secret overrides `Tool::logged` to keep only their length or a safe part, as `type`, `key` and `open_url` do. Nothing an agent sends goes in the daemon's output.
- **The `hypr-computer` commands** are `rust/crates/cli`, the `hypr-computer` binary. It holds no state: each command asks the daemon on `control.sock`, next to `daemon.sock`, in the format in `domain::control`, and prints the answer. Without a daemon, no agent is working.
- **The notice** (#29) is `rust/crates/daemon/src/owner/notices.rs`, stepping `domain::notice`. The notification service is reached only through `ports::Notifications`; its D-Bus adapter is `rust/crates/adapters/src/notifications.rs` (zbus), on `$DBUS_SESSION_BUS_ADDRESS` or else `$XDG_RUNTIME_DIR/bus`, and only a `unix:` address: the daemon refuses `tcp:` and every other transport (#139). Tests use `spec29::Notifications`, a fake service on a private `dbus-daemon`.
- **The network** (#139): the daemon's only inet sockets are the website proxy's, and they are all made in `rust/crates/daemon/src/proxy.rs`, starting with `proxy::Listener::bind`. Don't add `TcpStream`, `TcpListener`, `UdpSocket` or a name lookup anywhere else in the daemon or a screen. `docs/design.md#no-network` says what is and isn't walled off.
- **The user's desktop** is reached only through `ports::Desktop`; its Hyprland adapter is `rust/crates/adapters/src/hyprland.rs`. Code for another desktop is another adapter behind the same trait. Tests use `support::hyprland`, a fake Hyprland that records what it is asked.
- **Black-box tests** are the files in `rust/tests/tests/`, one test binary each, found by Cargo: add a file, never a `[[test]]` block. Nothing but `lib.rs` goes at the `rust/tests/` root (the architecture test fails on it); helpers live in module dirs beside `tests/` and are pulled in with `#[path = "../support/mod.rs"] mod support;`. They start the real daemon, shim and screen with `rust/tests/support`, which gives each test its own runtime dir and a cleared environment. `hc-test-app` (`rust/tests/app/`) is a tiny Wayland app to put on a screen: it paints two colours and logs what happens to it, one JSON object per line; `support::app` starts it and reads its log. Never point a test at the real desktop or the real `$XDG_RUNTIME_DIR`.
- **Browser tests** use this machine's Chromium (`chromium`, `chromium-browser` or `google-chrome` on PATH), or the one `$HC_BROWSER` names. Without one they pass with a SKIPPED note, except on CI (`CI=true`), where they fail: a green CI means the browser features were tested. `HC_BROWSER=none` skips them on purpose, CI or not.
- **Tests and code come from different agents.** For each ticket a test agent writes the tests from the spec and pushes them to `tests/<ticket>` (they fail there: nothing is implemented). The implementation agent branches from that branch and opens the PR; it may not add, change or delete tests, and a wrong test is changed by the test agent on `tests/<ticket>`, then you rebase.
- **Test files** are everything under `tests/`, `rust/tests/` and `rust/crates/*/tests/`, plus `*.proptest-regressions`.
