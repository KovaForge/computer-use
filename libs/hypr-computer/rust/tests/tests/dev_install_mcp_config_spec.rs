//! #35: the developer install leaves an MCP client config for the installed
//! shim, for an agent to load by hand (`claude --mcp-config <file>`), beside
//! the Python version's registration, which it never touches. Written from
//! the spec alone; spec35/ says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec35/mod.rs"]
mod spec35;

use std::fs;
use std::path::PathBuf;

use serde_json::Value;
use spec35::World;
use spec35::systemd::Systemd;
use support::Shim;

#[test]
fn the_mcp_config_starts_the_installed_shim() {
    let world = World::new();
    world.install().assert_ok("the install");
    let file = world.lib_dir().join("mcp.json");
    let text = fs::read_to_string(&file)
        .unwrap_or_else(|e| panic!("no MCP config at {}: {e}", file.display()));
    let config: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} isn't JSON ({e}):\n{text}", file.display()));
    let servers = config["mcpServers"]
        .as_object()
        .unwrap_or_else(|| panic!("{} has no mcpServers:\n{text}", file.display()));
    let names: Vec<&String> = servers.keys().collect();
    assert_eq!(
        names,
        ["hypr-computer-rust"],
        "one server, named apart from the Python version's hypr-computer"
    );
    let server = &servers["hypr-computer-rust"];
    if let Some(kind) = server.get("type") {
        assert_eq!(kind, "stdio");
    }
    let command = PathBuf::from(server["command"].as_str().unwrap_or_default());
    assert_eq!(
        command,
        world.installed("hypr-computer-shim"),
        "the config must start the installed shim, by its absolute path"
    );
    let args: Vec<String> = match server.get("args") {
        None => Vec::new(),
        Some(a) => a
            .as_array()
            .unwrap_or_else(|| panic!("args isn't a list: {a}"))
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect(),
    };

    // An agent starting it as the config says reaches the socket-activated daemon.
    let systemd = Systemd::listen(&world);
    let _daemon = systemd.start_service();
    let mut cmd = world.command(&command);
    cmd.args(&args);
    if let Some(env) = server.get("env").and_then(Value::as_object) {
        for (k, v) in env {
            cmd.env(k, v.as_str().unwrap_or_default());
        }
    }
    let mut shim = Shim::spawn(cmd);
    let init = shim.initialize();
    assert_eq!(init["serverInfo"]["name"], "hypr-computer");
    assert_eq!(shim.screenshot().width, 1280);
}
