# Fork patches on `cua-driver-rs 0.84.1`

This branch is the Computer Use driver that OpenBot's KovaForge fork ships on Linux x64.
Base: upstream tag `cua-driver-rs-v0.84.1` (`7146d0d8ae`), the version OpenBot is tested with.
The full ledger is `PATCHES.md` on `main`.

| Patch | Commits | What it fixes | Upstream status |
| --- | --- | --- | --- |
| `#1` | `7b31553e5f`, `9929ba5ee3` | Finds the live Hyprland IPC socket when `HYPRLAND_INSTANCE_SIGNATURE` is stale or unset. Same code as `0e920fcb43` and `d602bddb92` from `main`. | Merged upstream as [trycua/cua#10135](https://github.com/trycua/cua/pull/10135), first released in 0.85.0. Drop this branch when OpenBot pins a release that has it. |

Known limit: the optional Hyprland input plugin (`hyprland_input.rs`) still finds its socket only through
`HYPRLAND_INSTANCE_SIGNATURE`. After a compositor restart windows are listed again, but plugin input is
refused until the driver starts with the new signature.

Release files are built on the KovaForge host (glibc 2.44) and may not start on older Linux systems.

Build: `cargo build --locked --release -p cua-driver --features cua-driver/portal-input` in `libs/cua-driver/rust`.
Releases use the tag `kf-cua-driver-<version>-<N>`. Never push a `cua-driver-rs-v*` tag here.
