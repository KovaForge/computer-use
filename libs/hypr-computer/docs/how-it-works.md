# How it works

The parts of hypr-computer, its limitations and the projects it builds on. [The design](design.md) has the whole picture. In short:

- **One daemon per login session.** A systemd user socket starts `hypr-computer-daemon` when the first agent connects, and starts it again if it crashes.
- **A tiny shim per agent.** Each agent starts `hypr-computer-shim` as its MCP server. The shim only joins the agent's input and output to the daemon's socket, so a session ends the moment its agent does, however it died.
- **A screen of its own for each agent.** `hypr-computer-screen` is a small Wayland compositor built on [Smithay](https://github.com/Smithay/smithay). The agent's apps run on it, one at a time at full size, and the daemon reads its pixels and gives it input directly. Your windows, focus, workspace and pointer are never touched.
- **Live views.** Each screen also shows itself as a window on workspace 10 of your Hyprland desktop, watch-only until you click into it to take over.
- **One guard.** Every tool call passes through one check in the daemon for the stop switch, your limits and a take-over, and is written to your private action log.
- **One proxy.** The daemon's only way onto the network is a filtering proxy on 127.0.0.1 that the agents' browsers use. See [No network](reference.md#no-network).

## Benchmarks

The [`bench/`](../bench/README.md) folder runs six real desktop tasks with Claude Code in headless mode, using only hypr-computer's tools. Each answer is checked on the machine. It runs against v1.0 and v0.8, with the same tasks and seeds, so the two can be compared.

```bash
# v1.0: builds rust/ on the target, or use binaries there with --rust-bin DIR
python3 bench/run.py --host <ssh-host> --target rust --sync . --label v1 --reps 3
# v0.8, from the tag v0.8.0 (the Python server is no longer in the repo), with the same system prompt
python3 bench/run.py --host <ssh-host> --sync . --prompt neutral --label v08 --reps 3
python3 bench/compare.py bench/results/A.jsonl bench/results/B.jsonl
```

With `--target rust` the runner starts a headless daemon of its own, and the agent works on its own screen. [The bench's README](../bench/README.md) has the options, such as `--without` and `--setup-only`. See [the v1.0 benchmark results](https://github.com/malik-na/hypr-computer/pull/120#issuecomment-7271834345).

## Limitations

- Hyprland only, for the live views, `watch` and the fallback notice. Agents' screens work without it.
- Chromium-family browsers only, for `open_url`.
- X11-only apps don't run on an agent's screen.
- At most 4 live views are shown at once.
- The proxy limits only what goes through it. See [Limits](reference.md#limits).

## Acknowledgements

hypr-computer is a thin layer over these projects:

| Project | Used for | License |
| --- | --- | --- |
| [Hyprland](https://github.com/hyprwm/Hyprland) | Placing the live views | BSD-3-Clause |
| [Smithay](https://github.com/Smithay/smithay) | The agents' screens | MIT |
| [rmcp](https://github.com/modelcontextprotocol/rust-sdk) | The MCP server | Apache-2.0 |
| [Tokio](https://github.com/tokio-rs/tokio) | The daemon's runtime | MIT |
| [zbus](https://github.com/dbus2/zbus) | Notifications | MIT |
| [pixman](https://gitlab.freedesktop.org/pixman/pixman), [libxkbcommon](https://github.com/xkbcommon/libxkbcommon) | Software rendering and keymaps | MIT |

The ideas for batching, returning a screenshot with an action, `zoom`, window focus, app launching and recording came from [cua](https://github.com/trycua/cua)'s cua-driver (MIT). No code was copied. None of these projects are bundled or modified here; each keeps its own license.

Built and tested on [Omarchy](https://omarchy.org) with Hyprland 0.56 and 0.57, on Apple Silicon MacBooks running Arch Linux ARM.
