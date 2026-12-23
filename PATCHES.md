# Fork patches on `cua-driver-rs 0.78.0`

This branch is the Computer Use driver that OpenBot's KovaForge fork ships on Linux x64.
Base: upstream tag `cua-driver-rs-v0.78.0` (`d7c182f4d8`), the version OpenBot is tested with.
The full ledger is `PATCHES.md` on `main`.

| Patch | Commits | What it fixes | Upstream status |
| --- | --- | --- | --- |
| `#1` | `0b301c16db`, `2a9e63e726` | Finds the live Hyprland IPC socket when `HYPRLAND_INSTANCE_SIGNATURE` is stale or unset. Port of `0e920fcb43` and `d602bddb92` from `main`; the 0.84 session-probe tests do not apply to 0.78.0 and are left out. | Merged upstream as [trycua/cua#10135](https://github.com/trycua/cua/pull/10135). Drop this branch when OpenBot pins a release that has it. |

Build: `cargo build --locked --release -p cua-driver --features cua-driver/portal-input` in `libs/cua-driver/rust`.
Releases use the tag `kf-cua-driver-<version>-<N>`. Never push a `cua-driver-rs-v*` tag here.
