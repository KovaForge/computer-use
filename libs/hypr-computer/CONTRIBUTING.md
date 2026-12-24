# Contributing to hypr-computer

Thanks for helping. Bug reports, docs fixes and code are all welcome.

## Before you start

- **Bugs:** open an issue with the bug template. Include the output of `hypr-computer check` and your `hyprctl version | head -1`.
- **Ideas and questions:** start a [discussion](https://github.com/malik-na/hypr-computer/discussions) first, so we can agree on the shape before you write code.
- **Security problems:** don't open an issue. See [SECURITY.md](SECURITY.md).

## Setting up

You need Linux (x86-64 or ARM64) with Rust, and for the full test suite: pixman, GBM, libxkbcommon, xkeyboard-config, foot, a DejaVu font and dbus-daemon.

```sh
# Debian / Ubuntu
sudo apt install libpixman-1-dev libgbm-dev libxkbcommon-dev xkb-data foot fonts-dejavu-core dbus-daemon
# Arch
sudo pacman -S pixman mesa libxkbcommon xkeyboard-config foot ttf-dejavu dbus
```

Browser tests use a Chromium-family browser on your `PATH` (or the one `HC_BROWSER` names), and skip without one.

## Checks

Run these from `rust/` before you open a pull request:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Test the installer without changing anything with `bash install.sh --dry-run`.

## How the code is organised

[AGENTS.md](AGENTS.md) is the full guide: the crate layout, the rules CI enforces, how to add a tool, and where tests live. [docs/design.md](docs/design.md) explains the design. The rules that most often catch people out:

- `domain` stays pure: no I/O, no async, no clock reads.
- No `unsafe`, and no `unwrap`, `expect` or `panic` outside tests.
- The daemon makes no network connections outside `proxy.rs`.
- Every stateful part has a TLA+ spec in `specs/`.

## Tests and code come from different authors

For each ticket, tests are written first from the spec and pushed to a `tests/<ticket>` branch. Implementation pull requests branch from there and **must not add, change or delete test files** (`tests/`, `rust/tests/`, `rust/crates/*/tests/`, `*.proptest-regressions`). The `tests-untouched` check enforces this. If you think a test is wrong, say so in the pull request; it's fixed on the `tests/<ticket>` branch and you rebase.

## Pull requests

- Keep each pull request to one change, and link the issue it closes.
- Write commit messages as `area: what changed`, for example `daemon: refuse tcp: bus addresses`.
- Update the docs when behaviour a user can see changes.
- Releases are cut by the maintainer with `scripts/release.sh`. Don't tag by hand.

By contributing you agree that your work is released under the project's [MIT license](LICENSE), and to follow the [code of conduct](CODE_OF_CONDUCT.md).
