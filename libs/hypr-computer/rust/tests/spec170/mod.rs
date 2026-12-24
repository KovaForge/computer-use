//! Helpers for the black-box tests of #170 (uninstall, interrupted installs,
//! safe re-pointing), written from the spec by an independent test agent, on
//! top of `spec40`'s `Lab`. Interface: tests/install/README.md, "#170".
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::spec40::install::{INSTALL_TIMEOUT, diff, make_profiles, read_json, snapshot};
use crate::spec40::{Lab, Ran, repo};

/// Every client, as `--clients=` takes them.
pub const ALL: &str = "--clients=claude,codex,opencode,gemini,cursor";

/// The client files, relative to the home.
pub const CLIENT_FILES: [&str; 4] = [
    ".codex/config.toml",
    ".config/opencode/opencode.json",
    ".gemini/settings.json",
    ".cursor/mcp.json",
];

/// Client files that already hold other servers and settings, and claude
/// with another server.
pub fn seed_clients(lab: &Lab) {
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

/// Makes the action log in `state` (`.../hypr-computer`) the user's only,
/// as the daemon the install starts makes it (#34): 0700 dirs, 0600 files.
pub fn private_log(state: &Path) {
    let log = state.join("log");
    for (path, mode) in [(state.to_path_buf(), 0o700), (log.clone(), 0o700)] {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    }
    for file in fs::read_dir(&log).unwrap() {
        let file = file.unwrap().path();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// The user's own data: saved profiles, an action log, settings.
pub fn user_data(lab: &Lab) {
    let h = lab.home();
    make_profiles(&lab.data_dir().join("profiles"));
    let log = h.join(".local/state/hypr-computer/log");
    fs::create_dir_all(&log).unwrap();
    fs::write(
        log.join("2026-11-30-session-1.jsonl"),
        "{\"tool\":\"click\",\"x\":1}\n",
    )
    .unwrap();
    private_log(&h.join(".local/state/hypr-computer"));
    let config = h.join(".config/hypr-computer");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.toml"), "[screen]\nwidth = 1440\n").unwrap();
}

/// Each client file parsed (codex's TOML as JSON), `null` if missing.
pub fn clients_parsed(lab: &Lab) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for rel in CLIENT_FILES {
        let path = lab.home().join(rel);
        let value = if rel.ends_with(".toml") {
            fs::read_to_string(&path).ok().map_or(Value::Null, |t| {
                serde_json::to_value(t.parse::<toml::Table>().unwrap()).unwrap()
            })
        } else {
            read_json(&path).unwrap_or(Value::Null)
        };
        out.insert(rel.to_owned(), value);
    }
    out
}

/// The machine as a test compares it: every file under the home (but the
/// `skip`ped ones), claude's registrations, and the units systemd has enabled.
pub fn machine(lab: &Lab, skip: &[&str]) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = snapshot(&lab.home(), skip)
        .into_iter()
        .map(|(k, v)| (format!("home/{k}"), v))
        .collect();
    for (k, v) in snapshot(&lab.state().join("claude"), &[]) {
        out.insert(format!("claude/{k}"), v);
    }
    for (k, v) in snapshot(&lab.state().join("systemd/enabled"), &[]) {
        out.insert(format!("enabled/{k}"), v);
    }
    out
}

#[track_caller]
pub fn assert_same(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
    what: &str,
) {
    let d = diff(before, after);
    assert!(d.is_empty(), "{what}:\n{}", d.join("\n"));
}

/// A v1.0.0 install, registered with every client, the socket active (so
/// the fake systemd runs a daemon).
pub fn installed(lab: &Lab) -> PathBuf {
    let stage = lab.publish("v1.0.0", &[], false, true);
    lab.install(&["--yes", "--no-system", ALL])
        .assert_ok("the install");
    lab.activate_socket();
    stage
}

/// `bash <script> --uninstall ARGS...` as the user runs it.
pub fn uninstall_with(lab: &Lab, script: &Path, args: &[&str]) -> Ran {
    let mut cmd = lab.installer_command(Path::new("bash"));
    cmd.arg(script).arg("--uninstall").args(args);
    lab.run(cmd, INSTALL_TIMEOUT)
}

/// The installed copy of the installer.
pub fn installed_script(lab: &Lab) -> PathBuf {
    lab.lib().join("install.sh")
}

/// The checkout's installer, as `curl ... | bash -s -- --uninstall` runs it.
pub fn checkout_script() -> PathBuf {
    repo().join("install.sh")
}

/// Asserts nothing of the install is left: binaries, units, the command's
/// link, the runtime dir, a running daemon, the enabled socket, any
/// client's hypr-computer entry.
#[track_caller]
pub fn assert_nothing_left(lab: &Lab, ran: &Ran) {
    let said = ran.said();
    assert!(
        !lab.lib().exists(),
        "{} is left\n{said}",
        lab.lib().display()
    );
    for unit in ["hypr-computer.socket", "hypr-computer.service"] {
        assert!(
            !lab.units().join(unit).exists(),
            "the unit {unit} is left\n{said}"
        );
        assert!(!lab.enabled(unit), "{unit} is still enabled\n{said}");
    }
    let link = lab.home().join(".local/bin/hypr-computer");
    assert!(
        link.symlink_metadata().is_err(),
        "{} is left\n{said}",
        link.display()
    );
    assert!(!lab.env.socket().exists(), "a stale daemon.sock is left");
    assert!(
        !lab.runtime_files().exists(),
        "{} is left\n{said}",
        lab.runtime_files().display()
    );
    assert_eq!(
        lab.processes_under(&lab.home()),
        Vec::<u32>::new(),
        "a daemon still runs the removed binaries\n{said}"
    );
    for client in ["claude", "codex", "opencode", "gemini", "cursor"] {
        assert_eq!(
            lab.entry(client),
            None,
            "{client} still has a hypr-computer server\n{said}"
        );
    }
}

pub mod interrupt;
