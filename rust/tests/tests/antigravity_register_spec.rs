//! Antigravity client registration: `hypr-computer register antigravity` and
//! installer auto-detection (`~/.gemini/config/mcp_config.json`).
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

use std::fs;
use std::path::PathBuf;

use serde_json::json;
use spec40::Lab;
use spec40::install::read_json;

fn antigravity_config(lab: &Lab) -> PathBuf {
    lab.home().join(".gemini/config/mcp_config.json")
}

#[test]
fn antigravity_registers_repoints_and_removes_while_keeping_other_servers() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    let cfg = antigravity_config(&lab);
    fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    fs::write(
        &cfg,
        json!({"mcpServers": {"other": {"command": "other-mcp"}}}).to_string(),
    )
    .unwrap();

    lab.install(&["--yes", "--no-system", "--clients=antigravity"])
        .assert_ok("install with antigravity");

    let doc = read_json(&cfg).unwrap();
    assert_eq!(doc["mcpServers"]["other"]["command"], "other-mcp");
    let shim = lab
        .home()
        .join(".local/lib/hypr-computer/hypr-computer-shim");
    assert_eq!(
        doc["mcpServers"]["hypr-computer"]["command"],
        shim.display().to_string()
    );
    assert!(doc["mcpServers"]["hypr-computer"].get("args").is_none());

    // Uninstall removes only hypr-computer.
    lab.install(&["--uninstall", "--yes"])
        .assert_ok("uninstall");
    let after = read_json(&cfg).unwrap();
    assert_eq!(after["mcpServers"]["other"]["command"], "other-mcp");
    assert!(after["mcpServers"].get("hypr-computer").is_none());
}

#[test]
fn auto_detects_antigravity_only_when_antigravity_is_present() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    fs::create_dir_all(lab.home().join(".gemini")).unwrap();

    // Plain ~/.gemini without Antigravity should not create mcp_config.json.
    lab.install(&["--yes", "--no-system"])
        .assert_ok("install with plain gemini");
    assert!(
        !antigravity_config(&lab).exists(),
        "antigravity should not be registered when only ~/.gemini exists"
    );

    // Once ~/.gemini/antigravity-cli exists, auto-detection picks it up.
    fs::create_dir_all(lab.home().join(".gemini/antigravity-cli")).unwrap();
    lab.install(&["--yes", "--no-system"])
        .assert_ok("install with antigravity dir");
    let doc = read_json(&antigravity_config(&lab)).unwrap();
    let shim = lab
        .home()
        .join(".local/lib/hypr-computer/hypr-computer-shim");
    assert_eq!(
        doc["mcpServers"]["hypr-computer"]["command"],
        shim.display().to_string()
    );
}
