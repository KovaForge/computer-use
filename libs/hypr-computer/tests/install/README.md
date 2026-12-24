# #40: the v1.0.0 cutover, and #124 — the interface the tests assume

Written by the test agent from #40, #124, #39 and #35, before any
implementation. The implementation may not change the tests; a wrong test is
changed on its `tests/40-k` branch. This file is the contract: where a test
and this file disagree, ask for the test to be fixed.

Owner decisions this follows: the cutover is automatic at v1.0.0 (no
previews); an agent never uses the user's screen; the Python server is
deleted in v1.0.0; nothing may ever delete saved browser profiles.

## The stack (one feature per PR)

| Branch | Feature | Tests |
|---|---|---|
| `tests/40-1` | #124: `install.sh`'s download fallback keeps `profiles/` (a Python-era fix) | `tests/test_install_profiles.py` (pytest, in `ci`) |
| `tests/40-2` | the CLI's `check` and `version` | `rust/tests/tests/cli_check_spec.rs`, `cli_version_spec.rs` |
| `tests/40-3` | the v1.0 installer: a fresh install from a release's binaries, every client registered with the shim | `rust/tests/tests/install_*_spec.rs`, `rust/tests/spec40/` |
| `tests/40-4` | `hypr-computer update`; v0.8 → v1.0 cutover; v1.x → v1.y update; rollback | `rust/tests/tests/cli_update_spec.rs`, `tests/e2e/update.sh` |
| `tests/40-5` | `scripts/release.sh` attaches the binaries and keeps the versions in step | `rust/tests/tests/release_assets_spec.rs` |
| `tests/40-6` | the Python server is gone from the repo | `rust/tests/tests/no_python_spec.rs`; the pytest suite is deleted |

#35's developer install (the unit files, `scripts/dev-install.sh`, the
`spec35` helpers) is on `main`; the stack builds on it.

No test needs root, the user's real systemd, real agent clients or a live
Hyprland session. Each one runs in a throwaway `HOME` and
`XDG_RUNTIME_DIR` with the fakes in [`fakes/`](fakes) first on `PATH`.

## Paths

| What | Where |
|---|---|
| saved browser profiles (never deleted, never changed by any install, update or rollback) | `$XDG_DATA_HOME/hypr-computer/profiles`, default `~/.local/share/hypr-computer/profiles` |
| the v0.8 Python install (a git checkout, or an unpacked tarball) | `~/.local/share/hypr-computer` (`--dir=`) — the same folder as the profiles' parent |
| user settings (never changed) | `~/.config/hypr-computer/` (`$XDG_CONFIG_HOME`), `~/.local/state/hypr-computer/` |
| v1.0 binaries | `~/.local/lib/hypr-computer/{hypr-computer,hypr-computer-daemon,hypr-computer-shim,hypr-computer-screen}`, mode 0755 |
| v1.0's installer, for `update` | `~/.local/lib/hypr-computer/install.sh` |
| the command | `~/.local/bin/hypr-computer`, a symlink to `~/.local/lib/hypr-computer/hypr-computer` |
| systemd user units | `~/.config/systemd/user/hypr-computer.{socket,service}`, as #35 writes them, plus `RemoveOnStop=yes` in the socket unit |
| the daemon's runtime dir | `$XDG_RUNTIME_DIR/hypr-computer/` (`daemon.sock`, `control.sock`, screens' files) |

## Layer 1 (#124): the Python installer keeps `profiles/`

`install.sh` (v0.8, Python) has a download fallback: when the install dir is
not a git checkout (or git is missing) it unpacks the release tarball into
`<dir>.new`, moves the old dir to `<dir>.prev`, and deletes `<dir>.prev` once
the new version passed its self-check. `profiles/` lives in that dir, so it
was deleted.

After the fix, for every path through `install.sh` (git update, fallback
update, fallback update whose self-check fails, fallback update to a tag whose
`plugin.json` doesn't match):

- `<dir>/profiles` exists afterwards with every file byte for byte, and the
  dirs' and files' modes, as before;
- no copy of the profiles is left in `<dir>.prev`, `<dir>.new` or
  `<dir>.failed` (a leftover copy is a copy of the user's logins);
- the rest behaves as on v0.8 (version, rollback, exit status).

This includes an update started by the **unfixed** v0.8.0 installer: its
first half (download, move aside) is old code, then it `exec`s the new
`install.sh ... --from=prev-dir`, which must move `profiles/` back from
`<dir>.prev` before it deletes it. The test takes v0.8.0's `install.sh` from
the tag `v0.8.0`, so the checkout needs tags (`git fetch --tags`; in CI,
`fetch-depth: 0`).

Test fakes: `hyprctl` (says Hyprland 0.56.2), `uv` (the self-check passes or
fails on demand; `--version` reads `plugin.json`), agent CLIs and `sudo`
that only log. Releases are tarballs served as `file://` URLs:
`HYPR_COMPUTER_REPO=file://<bare repo>`, with the tarballs at
`<bare repo>/archive/refs/tags/<tag>.tar.gz`.

## Layer 2: `hypr-computer check` and `hypr-computer version`

`hypr-computer version` prints the version of the build, one line, `X.Y.Z`,
equal to `[workspace.package] version` in `rust/Cargo.toml`, and exits 0. It
needs no daemon.

`hypr-computer check` checks the install the CLI belongs to: the binaries
**next to the CLI's own executable** (symlinks resolved), and the user's
systemd socket. It prints one line per check, each starting with `PASS `,
`WARN ` or `FAIL `. A `FAIL` line names what is wrong and how to fix it.
It exits 0 when there is no `FAIL` and then ends with the line
`hypr-computer is ready.`; otherwise it exits 1. It finishes in under 60 s.

It must FAIL when:

| Case | The FAIL line contains |
|---|---|
| one of `hypr-computer-daemon`, `hypr-computer-shim`, `hypr-computer-screen` next to the CLI is missing or not executable | that file name |
| the daemon next to the CLI can't serve an agent (for example it exits at once), **even while another, working daemon serves the user's socket** — an update's self-check must test the new binaries, not the daemon still running the old ones | `daemon` |
| the screen next to the CLI can't start (for example it exits at once) | `screen` |
| `systemctl --user is-active hypr-computer.socket` says it isn't active | `systemctl --user enable --now hypr-computer.socket` |

It WARNs (and still exits 0) when no Chromium-family browser is on `PATH`
(`chromium`, `google-chrome`, `google-chrome-stable`, `brave`, …); the line
contains `browser`. Other WARNs (Hyprland not reachable, no notification
service) are up to the implementation.

It never touches the user's desktop: it shows no notice, opens no live view,
and opens no session on the daemon that serves the user's agents. (Not
black-box tested here; the live proof checks it.)

## Layer 3: the v1.0 installer (fresh install)

`install.sh` at the repo root becomes the Rust installer, still run as
`curl -fsSL malik-na.github.io/hypr-computer | bash -s -- [options]` or
`bash install.sh [options]`.

Options: `--yes`, `--dry-run`, `--no-system`, `--clients=LIST|auto|none`
(LIST: `claude,codex,opencode,gemini,cursor`; `auto`, the default, is each
whose folder exists, as on v0.8), `--ref=TAG`, `--update`. Also accepted,
from a v0.8 installer handing over (layer 4): `--dir=PATH`, `--from=SHA|prev-dir`.

**Where the binaries come from.** A release's asset
`hypr-computer-linux-<arch>.tar.gz`, `<arch>` as `uname -m` prints it
(`x86_64`, `aarch64`), holding at its top level (no folder) the four
binaries and `install.sh`. URL:
`$HYPR_COMPUTER_RELEASES/download/<tag>/<asset>` with `--ref=<tag>`, else
`$HYPR_COMPUTER_RELEASES/latest/download/<asset>`.
`HYPR_COMPUTER_RELEASES` defaults to
`https://github.com/malik-na/hypr-computer/releases`; the tests set it to a
`file://` URL. No git, Python, `uv`, Rust toolchain or `gh` is needed or run.

**What a fresh install does**, in this order:

1. Put the four binaries in `~/.local/lib/hypr-computer/` (mode 0755, byte
   for byte as in the asset) and `install.sh` beside them; write the units and
   `systemctl --user daemon-reload`, `systemctl --user enable --now
   hypr-computer.socket`, as #35's `dev-install.sh` does (it may reuse it). It
   never starts, enables or restarts the service itself.
2. Run the self-check, `~/.local/lib/hypr-computer/hypr-computer check`, and
   print its lines. If it fails: exit non-zero, register no client, and leave
   the install in place so the user can fix the FAIL lines and re-run.
3. Link `~/.local/bin/hypr-computer` to the Rust CLI.
4. Register the shim with each client (below).

With `--no-system` it runs no `sudo` and no package manager. It never runs
`python3`, `python`, `uv`, `pip`, `cargo`, `rustc` or `rustup`.

**Client registration.** Every client gets a server named `hypr-computer`
whose command is the absolute path of the installed shim,
`$HOME/.local/lib/hypr-computer/hypr-computer-shim`, with no arguments:

| Client | How | Entry |
|---|---|---|
| claude | its CLI: `claude mcp remove --scope user hypr-computer` if one exists, then `claude mcp add --scope user hypr-computer -- <shim>` (stdio) | user scope |
| codex | `${CODEX_HOME:-~/.codex}/config.toml` | `[mcp_servers.hypr-computer]`, `command = "<shim>"`, `args` absent or `[]` |
| opencode | `${XDG_CONFIG_HOME:-~/.config}/opencode/opencode.json` | `{"type": "local", "command": ["<shim>"]}` at `mcp.servers.hypr-computer` (where v0.8 put it) or `mcp.hypr-computer` — exactly one |
| gemini | `~/.gemini/settings.json` | `mcpServers.hypr-computer`: `command` the shim, `args` absent or `[]` |
| cursor | `~/.cursor/mcp.json` | `mcpServers.hypr-computer`: `type: "stdio"`, `command` the shim, `args` absent or `[]` |

- Everything else in those files stays as it was (other servers, other keys).
  In the `hypr-computer` entry itself, keys other than `command`, `args` and
  `type` (for example `env`) are user settings and are kept.
- Running it again changes no client file and leaves the claude registration
  as it was.
- A client whose file isn't plain JSON (comments) is skipped with a message
  naming `docs/clients.md`, its file untouched; the others are still
  registered, and the install still succeeds.
- Agent CLIs run only when really installed: a mise "lazy" shim
  (`*/mise/shims/<cli>`) is run only if `mise which <cli>` succeeds, as on
  v0.8. A client whose CLI is missing is skipped with a warning.
- The codex, opencode, gemini and cursor CLIs are never run (their files are
  edited directly).

**The socket's runtime files.** The socket unit has `RemoveOnStop=yes`
(found by #35's live check: without it a stale `daemon.sock` stays after
the socket stops). Whenever an install step stops the socket for good —
`scripts/dev-install.sh --uninstall`, a rollback to v0.8 — no
`$XDG_RUNTIME_DIR/hypr-computer/daemon.sock` and no
`$XDG_RUNTIME_DIR/hypr-computer/` dir are left behind (if the dir didn't
exist before). The fake `systemctl` plays systemd here: stopping kills the
daemon with SIGKILL (systemd owns the socket file, so the daemon can't remove
it), and stopping the socket removes the file only if the unit says
`RemoveOnStop=yes`; the dir is the installer's to remove.

**Never touched:** `profiles/` and the user settings above; anything in
`~/.local/share/hypr-computer` other than the v0.8 install it replaces
(layer 4).

## Layer 4: update, cutover, rollback

**`hypr-computer update [ARGS...]`** (the Rust CLI) runs
`bash <dir>/install.sh --update ARGS...`, `<dir>` the folder of the CLI's
own executable with symlinks resolved, and exits with its status. If that
`install.sh` is missing it fails and says to re-run the install command
(`curl -fsSL malik-na.github.io/hypr-computer | bash`).

**`install.sh --update`** installs the latest release (or `--ref`) over the
current one and changes no client, other than re-pointing a stale
`hypr-computer` registration (below). With `--update`, `--clients` defaults to
`none`. If the release's binaries and `install.sh` are byte for byte the
installed ones, it says `already up to date` and changes nothing.

**The v0.8 → v1.0 cutover.** A v0.8 user runs `hypr-computer update`. v0.8's
own installer fetches tag `v1.0.0` (git checkout, or the tarball fallback
moving the old dir to `<dir>.prev`), checks that the new `plugin.json` says
`1.0.0` (so v1.0.0 keeps `.claude-plugin/plugin.json` with the right
version), then `exec`s v1.0's `install.sh <its args> --from=<old SHA|prev-dir>`.
That hand-over is fixed: v0.8 is already shipped. From there v1.0's
installer:

1. installs the binaries of the release whose version is in the new
   `<dir>/.claude-plugin/plugin.json`, the units and the socket, as a fresh
   install does, and runs the self-check;
2. if the self-check passes: re-points every client registration named
   `hypr-computer` (claude, codex, opencode, gemini, cursor) to the shim, as
   in layer 3, whether or not `--clients` names it; links
   `~/.local/bin/hypr-computer` to the Rust CLI; and removes the Python
   install: afterwards `~/.local/share/hypr-computer` holds only `profiles/`
   (if the user had one), unchanged, and no `<dir>.prev`, `<dir>.new` or
   `<dir>.failed` is left;
3. if the self-check fails: **rolls back** and exits non-zero, saying the
   previous version was restored.

The same cutover happens when v1.0's `install.sh` is run directly (not via
`update`) on a machine with a v0.8 install.

**Rollback restores exactly what was there before**, for the cutover and for
a v1.x → v1.y update alike. After a failed update, compared with just before
it:

- every file under `$HOME` is as it was (same paths, bytes and modes),
  except under `~/.cache`, `~/.local/state`, and the v0.8 checkout's `.git`
  (git's index and fetched objects change), whose `HEAD` is the same commit
  with no local change;
- for the cutover that means: v0.8 works again (`hypr-computer version`
  prints `0.8.0`), its client registrations still point at the Python server,
  and no Rust binary, unit or `install.sh` copy is left (unless a #35
  developer install was there before, which is then as it was);
- for a v1.x update: the previous binaries and `install.sh`, byte for byte;
- the socket's enabled state is as before;
- for the cutover: no daemon of the failed version runs, and no
  `$XDG_RUNTIME_DIR/hypr-computer/` is left (it didn't exist under v0.8).

## Layer 5: `scripts/release.sh`

On top of what it does today (and #36's live-run gate):

- It bumps the version in `.claude-plugin/plugin.json`, in
  `[workspace.package] version` in `rust/Cargo.toml`, and in `rust/Cargo.lock`
  for every workspace member (packages with no `source`), all to the same
  `X.Y.Z`, in the release commit. Nothing else in `Cargo.lock` changes, and
  it edits these files itself (it runs no `cargo`). In the repo these three
  versions are always equal, so `hypr-computer version` tells the truth.
- After CI passes on the release commit and before it tags: it downloads that
  commit's `binaries` artifacts (`gh run list ... --workflow binaries ...`,
  `gh run download <run> ...`, laid out as `tests/release/check_artifacts.sh
  --dir` expects), checks them with that script, and packs one
  `hypr-computer-linux-<arch>.tar.gz` per arch: the four binaries (mode 0755)
  and the release commit's `install.sh`, at the top level.
- It creates the GitHub release with both tarballs attached
  (`gh release create <tag> ... <files>` or `gh release upload <tag> <files>`).
- If the artifacts are missing or fail the check, it pushes no tag, creates no
  release, and says why.

## Layer 6: no Python server

The repo has no `server.py`, `server.py.lock`, `atspi_helper.py`,
`wl_input.py`, `bin/hypr-computer`, or Python test suite for them.
`.mcp.json` (the Claude Code plugin) starts the shim, not `uv`/`server.py`.
`README.md`, `AGENTS.md`, `docs/clients.md`, `docs/reference.md` and
`docs/how-it-works.md` no longer mention `server.py` or `uv run`
(`docs/design.md` may, as history). No `.py` file is left outside `bench/`
and `tests/`. `bench/` and `tests/test_bench.py` stay: the benchmark still
runs v0.8 as its baseline, which it can take from the tag `v0.8.0`.

## #170: uninstall, interrupted installs, safe re-pointing

Written by the test agent from #170, before any implementation, as a stack
on top of the above (one feature per PR):

| Branch | Feature | Tests |
|---|---|---|
| `tests/170-1` | `install.sh --uninstall` and `hypr-computer uninstall` | `rust/tests/tests/uninstall_spec.rs`, `cli_uninstall_spec.rs` |
| `tests/170-2` | an interrupted install or update leaves the previous version in place | `rust/tests/tests/install_interrupted_spec.rs` (helpers `spec170/interrupt.rs`) |
| `tests/170-3` | re-pointing a client never loses its registration | `rust/tests/tests/install_repoint_spec.rs` |

Helpers: `rust/tests/spec170/` (on top of `spec40`). All of them run in a
`Lab`: a throwaway `HOME` and `XDG_RUNTIME_DIR`, the fakes first on `PATH`.

### 170-1: uninstall

**`install.sh --uninstall [--yes] [--dry-run]`** (the checkout's copy, the
one `curl -fsSL malik-na.github.io/hypr-computer | bash -s -- --uninstall`
runs, or the installed `~/.local/lib/hypr-computer/install.sh`) removes the
v1.0 install. It downloads nothing and needs no network. Every other option
with `--uninstall` (`--no-system` excepted, accepted and ignored) is a usage
error: exit 2, nothing changed.

**`hypr-computer uninstall [ARGS...]`** (the Rust CLI) runs
`bash <dir>/install.sh --uninstall ARGS...`, `<dir>` the folder of the CLI's
own executable with symlinks resolved, and exits with its status, exactly as
`update` does with `--update`. If that `install.sh` is missing it fails and
names the command that uninstalls without it,
`curl -fsSL malik-na.github.io/hypr-computer | bash -s -- --uninstall`. It is
listed in `hypr-computer --help`. (Why the CLI offers it: the user finds
every other command there, and `update`'s precedent keeps one
implementation, in `install.sh`, so the curl form and the command can't
drift apart.)

Like the install, it asks on the terminal before changing anything unless
`--yes`; with no terminal and no `--yes` it changes nothing and exits 1,
saying to re-run with `--yes`. With `--dry-run` it says what it would remove
and changes nothing.

It removes, in this order of effect (the order of the steps is free):

- the socket and the service: `systemctl --user disable --now
  hypr-computer.socket` and `systemctl --user stop hypr-computer.service`,
  so no daemon runs the removed binaries; then the unit files
  `~/.config/systemd/user/hypr-computer.{socket,service}` and a
  `systemctl --user daemon-reload`;
- the daemon's runtime dir `$XDG_RUNTIME_DIR/hypr-computer/` (no
  `daemon.sock`, `control.sock` or dir is left);
- all of `~/.local/lib/hypr-computer/`: the binaries, `install.sh`, a
  developer install's `mcp.json`, temp files of an interrupted install — the
  dir itself;
- `~/.local/bin/hypr-computer` if it is a symlink into
  `~/.local/lib/hypr-computer/` (anything else there is the user's: kept);
- the `hypr-computer` server of every client, and nothing else in their
  files: claude through its CLI (`claude mcp remove --scope user
  hypr-computer`, only if the CLI is really installed — a mise lazy shim is
  run only if `mise which claude` succeeds); codex, opencode (either place),
  gemini and cursor in their files, every other server and key kept as it
  was (compared as parsed TOML/JSON; the layout may change as `register`
  changes it). A client file that has a `hypr-computer` entry but isn't
  plain JSON (comments) is left byte for byte as it was and named in the
  output; everything else is still removed and the exit status is 1.

It **keeps**, byte for byte, and no option changes that: saved browser
profiles (`$XDG_DATA_HOME/hypr-computer/profiles`, the owner's rule that
nothing ever deletes them), the action log (`$XDG_STATE_HOME/hypr-computer/`),
user settings (`$XDG_CONFIG_HOME/hypr-computer/`), anything else under
`~/.local/share/hypr-computer`, and everything else in `$HOME`. When
profiles exist, the output names their folder, so the user can delete them
by hand. (There is no `--purge` in v1.0: deleting logins is the user's own
act.)

It runs no `sudo`, package manager, Python, `uv`, `cargo` or agent CLI other
than `claude mcp remove`. It is idempotent: run again, or with nothing
installed, it exits 0 and changes nothing. Exit status: 0 when everything is
removed (or nothing was installed), 1 when something couldn't be (named in
the output) or the user said no, 2 for a usage error.

### 170-2: an interrupted install changes nothing

An install or update that stops before its end — a failed copy (disk full),
SIGINT (Ctrl-C), SIGTERM or SIGHUP (the terminal closed) — leaves what was
there before, as layer 4's rollback does:

- a **v1.x → v1.y update**: every file under `$HOME` as before (paths,
  bytes, modes; `~/.cache` and `~/.local/state` excepted): the previous
  binaries and `install.sh`, all of one version, byte for byte; the units as
  they were; no temp file in `~/.local/lib`; the socket's enabled state as
  before; the clients unchanged;
- a **fresh install**: no `~/.local/lib/hypr-computer`, unit,
  `~/.local/bin/hypr-computer`, runtime dir or enabled socket is left: the
  home is as before;
- the **v0.8 → v1.0 cutover**, also when v0.8's tarball fallback had moved
  v0.8 to `<dir>.prev` and put v1.0.0's tree in `<dir>` before handing over
  (`--dir=<dir> --from=prev-dir`): v0.8 is put back in `<dir>` as it was
  before v0.8's installer started (its files, `profiles/` inside it), no
  `<dir>.prev`, `<dir>.new` or `<dir>.failed` is left, and nothing of v1.0
  (binaries, units, the `~/.local/bin` link, an enabled socket, a runtime
  dir) remains.

It exits non-zero (SIGINT: 130, SIGTERM: 143, SIGHUP: 129 by convention; a
failed copy: 1) and, for an update or the cutover, says the previous version
was `restored`.

Also (added after the verifier's review):

- **The rollback puts each file back by replacing it** (a new file and a
  rename, as installing one does), never by writing over the new version's
  file in place: a file being run can't be, and a rollback cut short must
  not leave one half written.
- **The user's own `~/.local/bin/hypr-computer`** (a file, not a link):
  the install's link replaces it, and a rollback puts the file back byte for
  byte (no link, dangling or not), and still undoes every other step: the
  dirs it made, the clients' registrations, the runtime dir, and its temp dir
  (made with `mktemp`, so under `$TMPDIR` when set).
- **A Ctrl-C while the cutover removes v0.8** (after the self-check and the
  re-pointing) leaves one working version, never neither: v1.0 whole (its
  binaries, the command, the socket, the clients on the shim) with only
  v0.8's saved profiles left of v0.8 (files of the v1.0.0 tree v0.8 handed
  over may stay in `<dir>` when the removal is cut short), or v0.8 back as it
  was. The installer
  says `restored` only in the second case.

How the tests interrupt it, which the installer must allow:

- **A failed copy.** `tests/install/fakes/diskfull` is put on `PATH` as `cp`
  and `install`. The installer puts every file it installs under
  `~/.local/lib/` with `cp` or `install` from `PATH` (not `cat >` or
  `tar -C`), so the fault reaches it. When `$HC_FAKE_STATE/disk-full-after`
  holds `N`, the copy after the first `N` copies into `~/.local/lib/` writes
  half of the file, fails with `No space left on device` and removes the
  trigger (one fault, as when space is freed again); the rest pass through to
  the real program. Calls are in `$HC_FAKE_STATE/cp.log`. The tests check the
  fault fired.
- **A signal.** The installer runs in its own process group. When
  `$HC_FAKE_STATE/systemctl-interrupt` holds `VERB SIGNAL [WORD]` (for
  example `is-active INT check`), the fake `systemctl`'s first call with that
  verb, made by a program whose command line has the word `WORD` if one is
  given, removes the trigger and sends `SIGNAL` to its process group, as the
  terminal does on Ctrl-C, then dies of it. `is-active ... check` is the
  self-check's (`hypr-computer check` asks `systemctl --user is-active
  hypr-computer.socket`), so it lands after the new files are in place
  (the fake notes their inodes in `$HC_FAKE_STATE/interrupt-inodes` first): the
  installer must run the self-check as `~/.local/lib/hypr-computer/hypr-computer
  check` (layer 3), in the same process group (not a new session). A test also sends SIGINT to the
  group the moment anything under `~/.local/lib/hypr-computer` changes (in
  the middle of the copies), the moment its link replaces
  `~/.local/bin/hypr-computer`, and the moment the cutover's `<dir>.prev` is
  gone. Any of these may land at any point before the
  install's end; the result must be the same.

### 170-3: re-pointing never loses a registration

Whenever the installer points a client's `hypr-computer` server at the shim
(a fresh install, `--clients`, an update re-pointing a stale entry, the
cutover) and that fails, the client keeps the registration it had:

- **claude**: if `claude mcp add ... hypr-computer -- <shim>` fails after
  the old entry was removed, the old entry is added back (same scope,
  command and arguments), or the add happens first; either way, afterwards
  `claude`'s `hypr-computer` is what it was. The fake `claude` makes that
  add fail: while `$HC_FAKE_STATE/claude-add-fails` exists, an `mcp add`
  whose arguments contain the file's text (empty: every add) fails and
  changes nothing. The installer may read the old entry with `claude mcp get
  hypr-computer` (the fake prints `Scope:`, `Command:` and `Args:` as the
  real one does).
- **file clients** (codex, opencode, gemini, cursor): a write that fails
  (the folder read-only, the file system full) leaves the file byte for byte
  as it was, with its mode, and no temp file in its folder.
  `hypr-computer register` exits non-zero then, naming the file.
- **claude's scopes** (owner's decision, after the verifier's review):
  re-pointing and uninstalling touch only claude's user and local scope. A
  project's `./.mcp.json` (shared with a team, maybe in git) is never
  changed: its `hypr-computer` entry stays byte for byte, and the output
  names `.mcp.json`. With `hypr-computer` in both local and user scope, a
  failed add puts back only what the installer removed (the user-scope entry
  is never removed in the local one's place). A user-scope `hypr-computer`
  that is an http or sse server (`claude mcp get` shows no command for it)
  is never removed. The fake `claude` keeps each scope apart (see its
  header): `get` shows local over project over user, `remove` without
  `--scope` refuses a name in more than one, project entries are in
  `./.mcp.json` of the directory it runs in.
- The install names each client it couldn't point (the "Needs manual setup"
  line) and otherwise ends as it would have.
- **In the cutover**, a client still registered to the Python server would
  be left pointing at a deleted program, so a client that can't be
  re-pointed makes the cutover roll back as a failed self-check does: exit
  non-zero, `restored`, everything as before (layer 4's rollback), the
  client named.

## Running them

- Layer 1: `uv run --no-project --with pytest --with 'mcp<2' --with pillow pytest -q tests/test_install_profiles.py`
- Layers 2–6: `cargo test -p workspace-tests --test <name>` from `rust/`, as in CI.
- #170: `cargo test -p workspace-tests --test uninstall_spec --test cli_uninstall_spec --test install_interrupted_spec --test install_repoint_spec` from `rust/`.
- Layer 4's end-to-end: `bash tests/e2e/update.sh` (or with
  `HC_BINARIES=<dir of release binaries>`). It needs no Hyprland session any
  more, only Linux, git, curl, tar, python3 and the tag `v0.8.0`.
