//! #40: the v1.0 installer registers the shim with each agent client:
//! claude through its CLI, codex, opencode, gemini and cursor in their files,
//! keeping everything else in them. Interface: tests/install/README.md,
//! "Layer 3", "Client registration".
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

use std::fs;

use serde_json::json;
use spec40::Lab;
use spec40::install::{CLIENTS, read_json};

const ALL: &str = "--clients=claude,codex,opencode,gemini,cursor";

/// Client files that already hold other servers and settings.
fn seed(lab: &Lab) {
    let h = lab.home();
    fs::create_dir_all(h.join(".codex")).unwrap();
    fs::write(
        lab.codex_config(),
        "model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"other-mcp\"\nargs = [\"--x\"]\n",
    )
    .unwrap();
    fs::create_dir_all(h.join(".config/opencode")).unwrap();
    fs::write(
        lab.opencode_config(),
        json!({"$schema": "https://opencode.ai/config.json", "theme": "tokyonight",
               "mcp": {"servers": {"other": {"type": "local", "command": ["other-mcp"]}}}})
        .to_string(),
    )
    .unwrap();
    fs::create_dir_all(h.join(".gemini")).unwrap();
    fs::write(
        lab.gemini_config(),
        json!({"theme": "Dracula", "mcpServers": {"other": {"command": "other-mcp"}}}).to_string(),
    )
    .unwrap();
    fs::create_dir_all(h.join(".cursor")).unwrap();
    fs::write(
        lab.cursor_config(),
        json!({"mcpServers": {"other": {"type": "stdio", "command": "other-mcp"}}}).to_string(),
    )
    .unwrap();
    fs::write(h.join(".claude.json"), "{}").unwrap();
    lab.claude_add("other", &["other-mcp", "--x"]);
}

#[test]
fn every_client_starts_the_installed_shim() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    seed(&lab);

    lab.install(&["--yes", "--no-system", ALL])
        .assert_ok("the install");

    for client in CLIENTS {
        lab.assert_points_at_shim(client);
    }
}

#[test]
fn everything_else_in_the_client_files_is_kept() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    seed(&lab);

    lab.install(&["--yes", "--no-system", ALL])
        .assert_ok("the install");

    let codex: toml::Table = fs::read_to_string(lab.codex_config())
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(codex["model"].as_str(), Some("o3"));
    assert_eq!(
        codex["mcp_servers"]["other"]["command"].as_str(),
        Some("other-mcp")
    );
    let oc = read_json(&lab.opencode_config()).unwrap();
    assert_eq!(oc["theme"], "tokyonight");
    assert_eq!(
        oc["mcp"]["servers"]["other"]["command"],
        json!(["other-mcp"])
    );
    let gemini = read_json(&lab.gemini_config()).unwrap();
    assert_eq!(gemini["theme"], "Dracula");
    assert_eq!(gemini["mcpServers"]["other"]["command"], "other-mcp");
    let cursor = read_json(&lab.cursor_config()).unwrap();
    assert_eq!(cursor["mcpServers"]["other"]["command"], "other-mcp");
    assert_eq!(
        lab.claude_server("other"),
        Some((
            "user".to_owned(),
            vec!["other-mcp".to_owned(), "--x".to_owned()]
        ))
    );
}

#[test]
fn auto_registers_only_the_clients_whose_folder_exists() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    fs::create_dir_all(lab.home().join(".gemini")).unwrap();
    fs::create_dir_all(lab.home().join(".cursor")).unwrap();

    lab.install(&["--yes", "--no-system"])
        .assert_ok("the install");

    lab.assert_points_at_shim("gemini");
    lab.assert_points_at_shim("cursor");
    assert!(
        !lab.home().join(".codex").exists(),
        "codex isn't set up here"
    );
    assert!(
        !lab.home().join(".config/opencode").exists(),
        "opencode isn't set up here"
    );
    assert_eq!(lab.entry("claude"), None, "claude isn't set up here");
}

#[test]
fn running_it_again_changes_no_client() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    seed(&lab);
    lab.install(&["--yes", "--no-system", ALL])
        .assert_ok("the install");
    let files = [
        lab.codex_config(),
        lab.opencode_config(),
        lab.gemini_config(),
        lab.cursor_config(),
    ];
    let before: Vec<Vec<u8>> = files.iter().map(|f| fs::read(f).unwrap()).collect();
    let claude = lab.claude_server("hypr-computer");

    lab.install(&["--yes", "--no-system", ALL])
        .assert_ok("the second install");

    for (f, b) in files.iter().zip(&before) {
        assert_eq!(
            &fs::read(f).unwrap(),
            b,
            "{} changed on a re-run",
            f.display()
        );
    }
    assert_eq!(lab.claude_server("hypr-computer"), claude);
}

#[test]
fn the_entrys_own_settings_are_kept() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    fs::create_dir_all(lab.home().join(".gemini")).unwrap();
    fs::write(
        lab.gemini_config(),
        json!({"mcpServers": {"hypr-computer": {"command": "uv", "args": ["run", "x"],
               "env": {"HYPR_COMPUTER_MAX_EDGE": "1024"}, "timeout": 30000}}})
        .to_string(),
    )
    .unwrap();

    lab.install(&["--yes", "--no-system", "--clients=gemini"])
        .assert_ok("the install");

    lab.assert_points_at_shim("gemini");
    let entry = lab.entry("gemini").unwrap();
    assert_eq!(
        entry["env"],
        json!({"HYPR_COMPUTER_MAX_EDGE": "1024"}),
        "{entry:#}"
    );
    assert_eq!(entry["timeout"], 30000, "{entry:#}");
}

#[test]
fn a_file_with_comments_is_left_alone_and_the_rest_still_registered() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    fs::create_dir_all(lab.home().join(".cursor")).unwrap();
    let commented = "{\n  // my servers\n  \"mcpServers\": {}\n}\n";
    fs::write(lab.cursor_config(), commented).unwrap();
    fs::create_dir_all(lab.home().join(".gemini")).unwrap();

    let ran = lab.install(&["--yes", "--no-system", "--clients=cursor,gemini"]);

    ran.assert_ok("the install");
    assert_eq!(fs::read_to_string(lab.cursor_config()).unwrap(), commented);
    assert!(
        ran.lines().iter().any(|l| l.contains("docs/clients.md")),
        "it says where the manual snippet is\n{}",
        ran.said()
    );
    lab.assert_points_at_shim("gemini");
}

#[test]
fn a_lazy_mise_shim_of_claude_is_never_run() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    fs::remove_file(lab.fakebin().join("claude")).unwrap();
    let shims = lab.env.path("mise/shims");
    fs::create_dir_all(&shims).unwrap();
    fs::copy(spec40::fakes().join("forbidden"), shims.join("claude")).unwrap();
    fs::write(lab.home().join(".claude.json"), "{}").unwrap();

    let mut cmd = lab.installer_command(std::path::Path::new("bash"));
    cmd.env("PATH", format!("{}:{}", shims.display(), lab.path()))
        .arg(spec40::repo().join("install.sh"))
        .args(["--yes", "--no-system", "--clients=claude"]);
    let ran = lab.run(cmd, spec40::install::INSTALL_TIMEOUT);

    ran.assert_ok("the install");
    assert_eq!(
        lab.forbidden_calls(),
        Vec::<String>::new(),
        "a mise shim downloads the whole agent when run; ask `mise which` first"
    );
}
