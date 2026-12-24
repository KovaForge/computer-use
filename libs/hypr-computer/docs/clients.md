# Connecting your agent

The [installer](../README.md#install) registers hypr-computer with Claude Code, Codex, opencode, Gemini CLI, Antigravity and Cursor for you, and links the built-in agent skill (`SKILL.md`) into `~/.agents/skills/hypr-computer` and each installed client's skills folder. Most people don't need this page; use it for any other client, or to set one up by hand.

## Built-in agent skill

hypr-computer bundles a `hypr-computer` skill (`SKILL.md`) so agents know its tools, batching, accessibility controls and workflow replay right away. The installer links it automatically; if you add a new agent later or want to manage it by hand:

```bash
hypr-computer skill install    # write SKILL.md and link it into agents' skill folders
hypr-computer skill print      # print SKILL.md to stdout
hypr-computer skill path       # print where this install's SKILL.md lives
hypr-computer skill uninstall  # remove this install's skill links
```

## Requirements

- **Image support.** `screenshot` returns MCP `image` content. Both the client
  and the model must accept images in tool results. Without that, the model
  can't see the screen, and clicking blind doesn't work.
- **Screenshot size.** `screenshot` returns a 1280x800 PNG, below the size where
  Claude shrinks images, so click coordinates stay accurate. The size is fixed.

## Configuration snippets

Replace `/home/USER` with the real home directory in every snippet below. The
formats were checked against each client's official docs in November 2026.
"Images" says whether the client's docs say it passes the `screenshot` image to
the model. "Not documented" means: try `screenshot` once and ask the model
whether it can see the screen.

| Client | Passes images to the model | Official docs |
| --- | --- | --- |
| Claude Code | Yes | [Claude Code MCP docs](https://code.claude.com/docs/en/mcp) |
| Gemini CLI | Yes | [Gemini CLI MCP docs](https://geminicli.com/docs/tools/mcp-server/) |
| Antigravity | Yes | `~/.gemini/config/mcp_config.json` |
| Cursor | Yes | [Cursor MCP docs](https://cursor.com/docs/context/mcp) |
| Codex CLI | Not documented | [Codex MCP docs](https://learn.chatgpt.com/docs/extend/mcp?surface=cli) |
| VS Code (Copilot) | Not documented | [VS Code MCP docs](https://code.visualstudio.com/docs/agents/reference/mcp-configuration) |
| opencode | Not documented (reported unreliable) | [opencode MCP docs](https://opencode.ai/docs/mcp-servers/) |
| Zed | Not documented | [Zed MCP docs](https://zed.dev/docs/ai/mcp) |
| Goose | Not documented | [Goose extension docs](https://goose-docs.ai/docs/getting-started/using-extensions) |
| Cline | Not documented | [Cline MCP docs](https://docs.cline.bot/mcp/configuring-mcp-servers) |
| Windsurf | Not documented | [Windsurf MCP docs](https://docs.devin.ai/windsurf/plugins/cascade/mcp.md) |

### Claude Code

As a plugin. It starts the shim the [installer](../README.md#install) puts in
`~/.local/lib/hypr-computer`, so install first, with `--clients=none` to leave
Claude Code to the plugin:

```bash
claude plugin marketplace add malik-na/hypr-computer
claude plugin install hypr-computer@hypr-computer
```

Or as a plain MCP server, the shim the installer put in `~/.local/lib/hypr-computer`:

```bash
claude mcp add --transport stdio --scope user hypr-computer -- /home/USER/.local/lib/hypr-computer/hypr-computer-shim
```

Use only one of the two, or the tools show up twice.

### Codex CLI

```bash
codex mcp add hypr-computer -- /home/USER/.local/lib/hypr-computer/hypr-computer-shim
```

Or in `~/.codex/config.toml`:

```toml
[mcp_servers.hypr-computer]
command = "/home/USER/.local/lib/hypr-computer/hypr-computer-shim"
```

### Gemini CLI

In `~/.gemini/settings.json`, merged into any existing `mcpServers`:

```json
{
  "mcpServers": {
    "hypr-computer": {
      "command": "/home/USER/.local/lib/hypr-computer/hypr-computer-shim"
    }
  }
}
```

### Antigravity

In `~/.gemini/config/mcp_config.json`, merged into any existing `mcpServers`:

```json
{
  "mcpServers": {
    "hypr-computer": {
      "command": "/home/USER/.local/lib/hypr-computer/hypr-computer-shim"
    }
  }
}
```

### Cursor

In `~/.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "hypr-computer": {
      "type": "stdio",
      "command": "/home/USER/.local/lib/hypr-computer/hypr-computer-shim"
    }
  }
}
```

### VS Code (GitHub Copilot agent mode)

In `~/.copilot/mcp-config.json` (or `$COPILOT_HOME/mcp-config.json`):

```json
{
  "mcpServers": {
    "hypr-computer": {
      "type": "stdio",
      "command": "/home/USER/.local/lib/hypr-computer/hypr-computer-shim",
      "tools": ["*"]
    }
  }
}
```

The older per-profile setup still works:
`code --add-mcp '{"name":"hypr-computer","type":"stdio","command":"/home/USER/.local/lib/hypr-computer/hypr-computer-shim"}'`

### opencode

```bash
opencode mcp add hypr-computer --global -- /home/USER/.local/lib/hypr-computer/hypr-computer-shim
```

Or in `~/.config/opencode/opencode.json` (arguments go in the `command` array):

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "hypr-computer": {
        "type": "local",
        "command": ["/home/USER/.local/lib/hypr-computer/hypr-computer-shim"]
      }
    }
  }
}
```

### Zed

In Zed's settings file (open it with `zed: open settings file`):

```json
{
  "context_servers": {
    "hypr-computer": {
      "command": "/home/USER/.local/lib/hypr-computer/hypr-computer-shim",
      "env": {}
    }
  }
}
```

### Goose

In `~/.config/goose/config.yaml`:

```yaml
extensions:
  hypr-computer:
    name: hypr-computer
    type: stdio
    cmd: /home/USER/.local/lib/hypr-computer/hypr-computer-shim
    args: []
    enabled: true
    timeout: 300
```

### Cline

```bash
cline mcp add hypr-computer --yes -- /home/USER/.local/lib/hypr-computer/hypr-computer-shim
```

In the IDE extension, use MCP Servers → Configure → Configure MCP Servers and
add the following under `mcpServers`:

```json
"hypr-computer": {
  "command": "/home/USER/.local/lib/hypr-computer/hypr-computer-shim",
  "disabled": false,
  "autoApprove": []
}
```

### Windsurf

Use Cascade's "Open MCP config file" action. Which file it reads varies by
build. Add the following under `mcpServers`, then press refresh:

```json
"hypr-computer": {
  "command": "/home/USER/.local/lib/hypr-computer/hypr-computer-shim"
}
```

### Any other MCP client

Register a **stdio** server named `hypr-computer`. Its command is
`/home/USER/.local/lib/hypr-computer/hypr-computer-shim`, with no arguments.
The shim only joins the client's input and output to the daemon, so the server
takes no environment: [settings](reference.md#settings) go to the daemon.
