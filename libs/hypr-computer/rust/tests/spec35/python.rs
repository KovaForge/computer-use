//! A home as v0.8's `install.sh` leaves it, with the Python version
//! registered with every agent, plus a unit of the user's own: what a
//! developer install must leave alone.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

use super::World;

/// Lays out the Python install in `world`'s home, and its runtime files.
pub fn install(world: &World) {
    let home = world.home();
    let dir = home.join(".local/share/hypr-computer");
    let server = dir.join("server.py");
    let files: &[(&str, &str)] = &[
        (
            ".local/share/hypr-computer/server.py",
            "# /// script\n# dependencies = [\"mcp<2\"]\n# ///\nprint('v0.8')\n",
        ),
        (
            ".local/share/hypr-computer/install.sh",
            "#!/usr/bin/env bash\necho python installer\n",
        ),
        (
            ".local/share/hypr-computer/bin/hypr-computer",
            "#!/usr/bin/env bash\necho python hypr-computer \"$@\"\n",
        ),
        (
            ".local/share/hypr-computer/.claude-plugin/plugin.json",
            "{\"name\": \"hypr-computer\", \"version\": \"0.8.0\"}\n",
        ),
        (
            ".local/share/hypr-computer/.git/HEAD",
            "ref: refs/heads/main\n",
        ),
        (
            ".claude.json",
            "{\"mcpServers\": {\"hypr-computer\": {\"command\": \"uv\", \"args\": [\"run\", \"--quiet\", \"--script\", \"SERVER\"]}}}\n",
        ),
        (".claude/settings.json", "{}\n"),
        (
            ".codex/config.toml",
            "[mcp_servers.hypr-computer]\ncommand = \"uv\"\nargs = [\"run\", \"--quiet\", \"--script\", \"SERVER\"]\n",
        ),
        (
            ".config/opencode/opencode.json",
            "{\"mcp\": {\"servers\": {\"hypr-computer\": {\"type\": \"local\", \"command\": [\"uv\", \"run\", \"--quiet\", \"--script\", \"SERVER\"]}}}}\n",
        ),
        (
            ".gemini/settings.json",
            "{\"mcpServers\": {\"hypr-computer\": {\"command\": \"uv\", \"args\": [\"run\", \"--quiet\", \"--script\", \"SERVER\"]}}}\n",
        ),
        (
            ".cursor/mcp.json",
            "{\"mcpServers\": {\"hypr-computer\": {\"type\": \"stdio\", \"command\": \"uv\", \"args\": [\"run\", \"--quiet\", \"--script\", \"SERVER\"]}}}\n",
        ),
        (
            ".config/systemd/user/my-own.service",
            "[Service]\nExecStart=/bin/true\n",
        ),
        (".local/state/hypr-computer/notes", "the user's\n"),
    ];
    for (path, text) in files {
        let path = home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text.replace("SERVER", &server.to_string_lossy())).unwrap();
    }
    for exe in ["install.sh", "bin/hypr-computer", "server.py"] {
        fs::set_permissions(dir.join(exe), fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::create_dir_all(home.join(".local/bin")).unwrap();
    symlink(
        dir.join("bin/hypr-computer"),
        home.join(".local/bin/hypr-computer"),
    )
    .unwrap();
    let wants = home.join(".config/systemd/user/default.target.wants");
    fs::create_dir_all(&wants).unwrap();
    symlink(
        home.join(".config/systemd/user/my-own.service"),
        wants.join("my-own.service"),
    )
    .unwrap();
    // While the user has stopped or limited agents, v0.8 keeps a file in the runtime dir.
    let run = world.env.runtime_dir();
    fs::write(run.join("hypr-computer.stop"), "").unwrap();
    fs::write(run.join("hypr-computer.grant"), "{\"apps\": [\"foot\"]}\n").unwrap();
}
