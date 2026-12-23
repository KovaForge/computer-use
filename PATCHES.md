# Fork patches (`KovaForge/computer-use`)

Base upstream: [`trycua/cua`](https://github.com/trycua/cua) `upstream/main` at `392046cd418f0422dc2369f93c23a18289de05f0` (`cua-driver-rs 0.84.1`).

Merge commit: `d1a83d6b89` (`chore(upstream): merge TryCUA through driver 0.84.1`), lockfile alignment: `9afaf423f9` (`build(realtime): align lockfile with workspace version 0.84.1`).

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
| `#1` | `0e920fcb43` | `crates/platform-linux/src/desktop.rs`, `crates/platform-linux/src/wayland/hyprland.rs`, `crates/cua-driver-core/src/cursor_sampler.rs` | When `HYPRLAND_INSTANCE_SIGNATURE` is unset/empty or its `.socket.sock` returns `NotFound` / `ConnectionRefused` (os error 111) after a Hyprland restart, scan `$XDG_RUNTIME_DIR/hypr/*/.socket.sock` (strict alphanumeric/`_` names, real dirs and Unix sockets only, no symlinks). `desktop.rs` falls back to `Compositor::Hyprland` when `XDG_CURRENT_DESKTOP` or `XDG_SESSION_DESKTOP` contains `Hyprland` (case-insensitive) so unset/empty signatures reach the fallback while `is_session()` still enforces peer-PID attestation. Prefer instances whose `hyprland.lock` names the active `WAYLAND_DISPLAY` and an alive PID, otherwise try newest connectable socket. Preserves `verify_capture_peer` peer-PID attestation, absolute `XDG_RUNTIME_DIR`, and rejection of invalid signatures. | Proposed upstream in [trycua/cua#10132](https://github.com/trycua/cua/pull/10132) (`hyprland.rs` and `desktop.rs` only; `cursor_sampler.rs` left out to keep the PR focused). Drop this patch once it ships in a release. **Merged upstream** as [trycua/cua#10135](https://github.com/trycua/cua/pull/10135) (stricter instance choice); #10132 is closed. **Shipped in OpenBot:** ported to 0.78.0 on branch `fork/cua-driver-0.78.0`, release `kf-cua-driver-0.78.0-1` (Linux x64). |
| `#2` | `147d4d075f` | `crates/cua-realtime/src/mcp.rs`, `crates/cua-realtime/src/symbiote.rs` | Adds the `a11y_snapshot` MCP tool (backed by `cua-driver call list_windows` + `get_window_state` with `CUA_DRIVER_RS_ENABLE_WAYLAND=1`, live `HYPRLAND_INSTANCE_SIGNATURE`, `kill_on_drop(true)`, and a 15s subprocess timeout; optional `window_id`, `pid`, `app`, `query`, `max_depth`). Extracts shared `discover_hyprland_signature` / `discover_hyprland_signature_in` (validating names, skipping symlinks, preferring matching `hyprland.lock` + alive PID) and wires it into `symbiote.rs` (`probe_display_server` and `hyprctl monitors -j`) as well as `mcp.rs`. | Fork-only |
| `#3` | `1b90c2ba8b` | `libs/cua-driver/scripts/README.md` | Remote (SSH) macOS installs failed to sign with `no identity found` until the signing keychain was in the user's search list. Documents the one-time step. | Docs only, not offered yet |
