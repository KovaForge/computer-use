# Fork patches (`KovaForge/computer-use`)

Our one computer-use fork (Mike, 24 Dec 2026). It holds two tools from two upstreams:

| Folder | What it is | Upstream | Base | Patch list |
| --- | --- | --- | --- | --- |
| everything except the row below | `cua-driver`: controls real desktops on Linux, macOS and Windows | [`trycua/cua`](https://github.com/trycua/cua), remote `upstream` | tag `cua-driver-rs-v0.85.1` | this file |
| `libs/hypr-computer/` | `hypr-computer`: the agents' own private screen on Hyprland (MIT, see its `LICENSE`) | [`malik-na/hypr-computer`](https://github.com/malik-na/hypr-computer), remote `hypr-upstream` | `v1.7.0` | [`libs/hypr-computer/PATCHES.md`](libs/hypr-computer/PATCHES.md) |

They stay two programs and two MCP servers: the private screen has none of the capture and input hooks `cua-driver` needs. `libs/hypr-computer/` came from `KovaForge/hypr-computer-use` with its full history; do no new work in that repo.

## Taking upstream updates

- **trycua:** `git fetch upstream --tags`, then merge a `cua-driver-rs-v*` release tag, not `main`. Never push those tags to this fork: they start upstream's release workflows.
- **hypr-computer:** once per clone, `git remote add --no-tags hypr-upstream https://github.com/malik-na/hypr-computer.git`. Then `git subtree pull --prefix=libs/hypr-computer hypr-upstream <tag>` with a release tag, not `main` (no `--squash`: the history is shared).

## Building and installing hypr-computer

```bash
cd libs/hypr-computer/rust && CARGO_FORK_DISABLE=1 cargo build --release --locked
cd .. && scripts/dev-install.sh --from=rust/target/release
```

A running daemon keeps the old binaries. When `hypr-computer status` shows no agent working, run `systemctl --user stop hypr-computer.service`; the next agent starts the new one. Its tests need `CARGO_FORK_DISABLE=1` and `umask 022` on our hosts.

## hypr-computer patches

Listed in [`libs/hypr-computer/PATCHES.md`](libs/hypr-computer/PATCHES.md). Base synced to `v1.7.0`; **#1** landed upstream (`#265` / `#283`), **#2**–**#8** remain active (latest: **#8**, notices that name the agent and the project it is testing via `[agent_names]` in `config.toml`).

## Fork-only crate (`cua-realtime`)

Added under `libs/cua-driver/rust/crates/cua-realtime/` and wired into `libs/cua-driver/rust/Cargo.toml`:

| Commit | Summary | Upstream status |
| --- | --- | --- |
| `e6bcac01ef` | Initial `cua-realtime` crate with host-adaptive Symbiote profiling | Fork-only |
| `318f93f899` | Zero-hosting local stdio MCP server | Fork-only |
| `b63d6f64ea` | Prefer Wayland `ydotool`/`wtype` on Hyprland with HiDPI scaling | Fork-only |
| `f4bcb4bb78` | Hex colors, capture coordinate metadata, rich action echoes, and `list_windows` | Fork-only |
| `9d574bb2d7` | Lockfile alignment for `cua-realtime` (`0.78.1`) | Fork-only |
| `9afaf423f9` | Lockfile alignment for `cua-realtime` (`0.84.1`) | Fork-only |

## Patches

| Patch | Commit | Files | What it fixes | Upstream status |
| --- | --- | --- | --- | --- |
| `#1` | `0e920fcb43`, dropped in `1c678e6461` | `platform-linux`, `cua-driver-core` | Hyprland session discovery after a restart. | **Dropped:** upstream has most of it since 0.85.0 ([trycua/cua#10135](https://github.com/trycua/cua/pull/10135)). One part is lost, and accepted: `cursor_sampler.rs` has no fallback when `HYPRLAND_INSTANCE_SIGNATURE` is missing or out of date, so a driver that outlives a Hyprland restart can record without cursor positions until it is restarted. OpenBot still ships it on 0.78.0: branch `fork/cua-driver-0.78.0`, release `kf-cua-driver-0.78.0-1` (Linux x64). |
| `#2` | `147d4d075f` | `crates/cua-realtime/src/mcp.rs`, `crates/cua-realtime/src/symbiote.rs` | Adds the `a11y_snapshot` MCP tool (backed by `cua-driver call list_windows` + `get_window_state` with `CUA_DRIVER_RS_ENABLE_WAYLAND=1`, live `HYPRLAND_INSTANCE_SIGNATURE`, `kill_on_drop(true)`, and a 15s subprocess timeout; optional `window_id`, `pid`, `app`, `query`, `max_depth`). Extracts shared `discover_hyprland_signature` / `discover_hyprland_signature_in` (validating names, skipping symlinks, preferring matching `hyprland.lock` + alive PID) and wires it into `symbiote.rs` (`probe_display_server` and `hyprctl monitors -j`) as well as `mcp.rs`. | Fork-only |
| `#3` | `1b90c2ba8b` | `libs/cua-driver/scripts/README.md` | Remote (SSH) macOS installs failed to sign with `no identity found` until the signing keychain was in the user's search list. Documents the one-time step. | Docs only, not offered yet |
