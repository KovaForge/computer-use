# hypr-computer

[![CI](https://github.com/malik-na/hypr-computer/actions/workflows/ci.yml/badge.svg)](https://github.com/malik-na/hypr-computer/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/malik-na/hypr-computer)](https://github.com/malik-na/hypr-computer/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)


https://github.com/user-attachments/assets/7f653699-8964-4924-b563-8260531785df


**Give your AI agent a screen of its own on Hyprland, so it can use apps and the web while you keep working.**

hypr-computer is a local [MCP](https://modelcontextprotocol.io) server. It lets agents like Claude Code, Codex, Cursor, Gemini CLI, Antigravity and opencode see a screen, click, type and browse the web. That screen is theirs, not yours.

## Why use it

- **Your desktop stays yours.** The agent works on a separate screen. Your windows, keyboard focus and mouse are never touched.
- **You can watch and take over.** Every agent's screen shows live on workspace 10. Click into it to take control. Press Escape twice to hand it back.
- **You set the limits.** Keep agents to certain apps or websites, or let them only look. Stop them all with one command.
- **It stays on your machine.** No account, no cloud service and no telemetry. Screenshots go only to your agent.

## Install

```bash
curl -fsSL malik-na.github.io/hypr-computer | bash
```

The installer shows its plan and asks before it changes anything. It never uses `sudo`. It downloads prebuilt binaries, sets up a background service, runs a self-check, connects the agents it finds, and installs the built-in `hypr-computer` agent skill (`SKILL.md`). To try release candidates or rolling `main` builds, see [Release channels](docs/reference.md#release-channels).

You need:

- Linux on x86-64 or ARM64, with systemd
- Hyprland, to watch your agents live (tested on 0.57.2)
- a Chromium-family browser, such as Chromium or Google Chrome, for web pages

Using VS Code, Zed, Cline or another agent? See [Connecting your agent](docs/clients.md).

## Try it

1. Restart your agent, so it loads its new tools.
2. Ask it: *"Open github.com in a private window and take a screenshot."*
3. Press Super+0 (workspace 10 in Hyprland's default keys), or run `hypr-computer watch`, to see it work.

The agent works on [a screen of its own](docs/reference.md#the-agents-screen), so you can keep using yours the whole time.

## Everyday commands

| Command | What it does |
| --- | --- |
| `hypr-computer watch` | Show the agents' screens on workspace 10 |
| `hypr-computer stop` | Stop every agent at once |
| `hypr-computer resume` | Let them go on |
| `hypr-computer status` | See which agents are working, stopped or taken over |
| `hypr-computer allow foot,browser --for 30m` | Keep agents to these apps for 30 minutes |
| `hypr-computer log <agent>` | See what an agent did |
| `hypr-computer check` | Check that everything works |
| `hypr-computer skill install` | Install or refresh the built-in agent skill (`SKILL.md`) |
| `hypr-computer update` | Install the latest release on your channel (`--channel=stable\|rc\|edge`, `--pre`) |
| `hypr-computer uninstall` | Remove hypr-computer |

`<agent>` is the name or number in the title of the agent's live view, such as `claude-code` or `2`. The reference lists [every command](docs/reference.md#the-hypr-computer-command).

## Private and safe

- **Your screen stays yours.** Each agent opens apps and pages on its own screen. Your windows, workspace and keyboard focus are left alone.
- **Nothing leaves your machine.** hypr-computer has no account, no telemetry and no network access of its own, apart from the proxy its browsers go through. Screenshots go only to your agent, which sends them to its own model provider.
- **You set the limits.** `allow` keeps agents to the apps you name, `--sites` keeps their browsers to the sites you name, and `--read-only` lets them only look. See [Limits](docs/reference.md#limits).
- **You'll always know.** A notification appears when an agent starts working and says where to watch it. It stays until you choose **OK** or **Stop agent**.
- **Password managers are off-limits.** Agents can't launch or see 1Password, Bitwarden, KeePassXC or system password prompts.
- **Every action is logged**, for you only, and kept for 3 days by default. Typed text is never stored, only its length.

hypr-computer is not a sandbox: the agent's apps run as you. See [Privacy](docs/reference.md#privacy) for the details.

## Troubleshooting

**The agent has no hypr-computer tools.**
Restart the agent. If they're still missing, run `hypr-computer check`.

**You can't see what the agent is doing.**
Press Super+0 or run `hypr-computer watch`. If nothing shows, run `hypr-computer check`.

**The agent can't see the screen.**
Your agent or its model can't read images. See [what your agent needs](docs/clients.md#requirements).

**Every action fails with "Stopped by the user".**
Run `hypr-computer status` to see which agents are stopped, then `hypr-computer resume`, or `hypr-computer resume <agent>` for one.

**Opening a web page says there is no browser.**
Install Chromium, or choose a browser with [`HYPR_COMPUTER_BROWSER`](docs/reference.md#settings).

**Your shell says `hypr-computer: command not found`.**
Add `~/.local/bin` to your `PATH`.

## Learn more

- [Connecting your agent](docs/clients.md): setup for every supported agent
- [Reference](docs/reference.md): every tool, command, limit and setting
- [How it works](docs/how-it-works.md): the parts, the limitations and the credits
- [Design](docs/design.md): the architecture and the safety rules in depth
- [Setup steps for AI agents](AGENTS.md), and notes for developers

## Get involved

- Questions and ideas: [GitHub Discussions](https://github.com/malik-na/hypr-computer/discussions)
- Bugs: [open an issue](https://github.com/malik-na/hypr-computer/issues/new/choose)
- Code and docs: read the [contributing guide](CONTRIBUTING.md)
- Security problems: report them privately, as the [security policy](SECURITY.md) explains
- Accessibility barriers: see [accessibility](ACCESSIBILITY.md)

## License

hypr-computer is released under the [MIT license](LICENSE).
