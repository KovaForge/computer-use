//! #170: pointing a client at the shim never loses its registration. If
//! claude's `mcp add` fails after the old entry was removed, the old entry
//! is put back (or the add came first); a file client's failed write leaves
//! the file byte for byte. In the cutover, a client that can't be re-pointed
//! rolls the cutover back, so no registration is left pointing at the
//! deleted Python server. Interface: tests/install/README.md, "170-3:
//! re-pointing never loses a registration".
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

#[path = "../spec170/mod.rs"]
mod spec170;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use spec40::Lab;
use spec40::install::snapshot;
use spec170::interrupt::{SKIP, assert_says_restored, bash, v08};
use spec170::{assert_same, checkout_script, installed, installed_script, machine, seed_clients};

/// claude's `mcp add` of `text` (the new shim) fails from now on.
fn claude_add_fails(lab: &Lab) {
    fs::write(lab.state().join("claude-add-fails"), lab.shim()).unwrap();
}

/// A folder made read-only until dropped, so nothing can be written in it.
struct ReadOnly(PathBuf);

impl ReadOnly {
    fn new(dir: &Path) -> Self {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
        ReadOnly(dir.to_path_buf())
    }
}

impl Drop for ReadOnly {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

#[track_caller]
fn assert_names(ran: &spec40::Ran, client: &str) {
    assert!(
        ran.lines().iter().any(|l| l.contains(client)),
        "the output names {client}, which needs manual setup\n{}",
        ran.said()
    );
}

#[test]
fn a_failed_claude_add_on_an_install_keeps_the_registration_it_had() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    fs::write(lab.home().join(".claude.json"), "{}").unwrap();
    lab.claude_add(
        "hypr-computer",
        &["/opt/old/hypr-computer-shim", "--legacy"],
    );
    let had = lab.claude_server("hypr-computer");
    claude_add_fails(&lab);

    let ran = lab.install(&["--yes", "--no-system", "--clients=claude"]);

    assert_eq!(
        lab.claude_server("hypr-computer"),
        had,
        "claude lost its hypr-computer registration when the add failed\n{}",
        ran.said()
    );
    assert_names(&ran, "claude");
}

#[test]
fn a_failed_claude_add_on_an_update_keeps_the_stale_registration() {
    let lab = Lab::for_installer();
    seed_clients(&lab);
    installed(&lab);
    // A registration the update re-points: somewhere else, with an argument.
    let mut rm = lab.command(&lab.fakebin().join("claude"));
    rm.args(["mcp", "remove", "--scope", "user", "hypr-computer"]);
    lab.run(rm, Duration::from_secs(10))
        .assert_ok("claude mcp remove");
    lab.claude_add(
        "hypr-computer",
        &["/opt/old/hypr-computer-shim", "--legacy"],
    );
    let had = lab.claude_server("hypr-computer");
    lab.publish("v1.0.1", &[], true, true);
    claude_add_fails(&lab);

    let ran = lab.run(
        bash(&lab, &installed_script(&lab), &["--update"]),
        spec40::install::INSTALL_TIMEOUT,
    );

    assert_eq!(
        lab.claude_server("hypr-computer"),
        had,
        "claude lost its hypr-computer registration when the add failed\n{}",
        ran.said()
    );
    assert_names(&ran, "claude");
}

#[test]
fn in_the_cutover_a_failed_claude_add_rolls_the_cutover_back() {
    let lab = Lab::for_installer();
    v08(&lab);
    lab.publish("v1.0.0", &[], false, true);
    let before = machine(&lab, &SKIP);
    claude_add_fails(&lab);

    let ran = lab.run(
        bash(&lab, &checkout_script(), &["--yes", "--no-system"]),
        spec40::install::INSTALL_TIMEOUT,
    );

    assert!(!ran.success(), "the cutover must fail\n{}", ran.said());
    assert_says_restored(&ran);
    assert_names(&ran, "claude");
    assert_same(
        &before,
        &machine(&lab, &SKIP),
        "a client that can't be re-pointed must roll the cutover back: v0.8 and its registrations as they were",
    );
}

#[test]
fn in_the_cutover_a_client_file_that_cant_be_written_rolls_the_cutover_back() {
    let lab = Lab::for_installer();
    v08(&lab);
    lab.publish("v1.0.0", &[], false, true);
    let _ro = ReadOnly::new(&lab.home().join(".gemini"));
    let before = machine(&lab, &SKIP);

    let ran = lab.run(
        bash(&lab, &checkout_script(), &["--yes", "--no-system"]),
        spec40::install::INSTALL_TIMEOUT,
    );

    assert!(!ran.success(), "the cutover must fail\n{}", ran.said());
    assert_says_restored(&ran);
    assert_names(&ran, "gemini");
    assert_same(
        &before,
        &machine(&lab, &SKIP),
        "a client that can't be re-pointed must roll the cutover back: v0.8 and its registrations as they were",
    );
}

#[test]
fn a_failed_write_on_an_update_leaves_the_client_file_byte_for_byte() {
    let lab = Lab::for_installer();
    seed_clients(&lab);
    installed(&lab);
    fs::write(
        lab.gemini_config(),
        json!({"theme": "Dracula", "mcpServers": {"other": {"command": "other-mcp"},
               "hypr-computer": {"command": "/opt/old/hypr-computer-shim",
                                 "env": {"HYPR_COMPUTER_MAX_EDGE": "1024"}}}})
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(lab.gemini_config(), fs::Permissions::from_mode(0o600)).unwrap();
    lab.publish("v1.0.1", &[], true, true);
    let _ro = ReadOnly::new(&lab.home().join(".gemini"));
    let before = snapshot(&lab.home().join(".gemini"), &[]);

    let ran = lab.run(
        bash(&lab, &installed_script(&lab), &["--update"]),
        spec40::install::INSTALL_TIMEOUT,
    );

    assert_same(
        &before,
        &snapshot(&lab.home().join(".gemini"), &[]),
        "a failed write must leave gemini's file (bytes, mode) and folder as they were",
    );
    assert_names(&ran, "gemini");
}

/// Each client's file, holding another server and a stale `hypr-computer`
/// entry, and padded past 1 KiB.
fn stale_files(lab: &Lab) -> Vec<(&'static str, PathBuf)> {
    let pad = "x".repeat(1500);
    let h = lab.home();
    for d in [".codex", ".config/opencode", ".gemini", ".cursor"] {
        fs::create_dir_all(h.join(d)).unwrap();
    }
    fs::write(
        lab.codex_config(),
        format!(
            "# {pad}\nmodel = \"o3\"\n\n[mcp_servers.other]\ncommand = \"other-mcp\"\n\n[mcp_servers.hypr-computer]\ncommand = \"/opt/old/shim\"\n"
        ),
    )
    .unwrap();
    fs::write(
        lab.opencode_config(),
        json!({"note": pad, "mcp": {"servers": {"other": {"type": "local", "command": ["other-mcp"]},
               "hypr-computer": {"type": "local", "command": ["/opt/old/shim"]}}}})
        .to_string(),
    )
    .unwrap();
    for file in [lab.gemini_config(), lab.cursor_config()] {
        fs::write(
            file,
            json!({"note": pad, "mcpServers": {"other": {"command": "other-mcp"},
                   "hypr-computer": {"command": "/opt/old/shim"}}})
            .to_string(),
        )
        .unwrap();
    }
    vec![
        ("codex", lab.codex_config()),
        ("opencode", lab.opencode_config()),
        ("gemini", lab.gemini_config()),
        ("cursor", lab.cursor_config()),
    ]
}

#[test]
fn register_into_a_read_only_folder_fails_and_leaves_the_file_byte_for_byte() {
    let lab = Lab::new();
    let lib = lab.binaries("lib", &[], &[]);
    for (client, file) in stale_files(&lab) {
        let dir = file.parent().unwrap().to_path_buf();
        let _ro = ReadOnly::new(&dir);
        let before = snapshot(&dir, &[]);

        let mut cmd = lab.command(&lib.join("hypr-computer"));
        cmd.args(["register", client]);
        let ran = lab.run(cmd, Duration::from_secs(20));

        assert!(!ran.success(), "{client}: the write failed\n{}", ran.said());
        assert!(
            ran.lines()
                .iter()
                .any(|l| l.contains(&*file.to_string_lossy())),
            "{client}: it names the file\n{}",
            ran.said()
        );
        assert_same(
            &before,
            &snapshot(&dir, &[]),
            &format!("{client}: a failed write must leave the file and its folder as they were"),
        );
    }
}

#[test]
fn register_on_a_full_disk_fails_and_leaves_the_file_byte_for_byte() {
    let lab = Lab::new();
    let lib = lab.binaries("lib", &[], &[]);
    for (client, file) in stale_files(&lab) {
        let dir = file.parent().unwrap().to_path_buf();
        let before = snapshot(&dir, &[]);

        // Files can't grow past 1 KiB: writes fail as on a full disk (EFBIG,
        // SIGXFSZ ignored, so the program sees the error).
        let mut cmd = lab.command(Path::new("bash"));
        cmd.args([
            "-c",
            "trap '' XFSZ; ulimit -f 1; exec \"$0\" register \"$1\"",
        ])
        .arg(lib.join("hypr-computer"))
        .arg(client);
        let ran = lab.run(cmd, Duration::from_secs(20));

        assert!(!ran.success(), "{client}: the write failed\n{}", ran.said());
        assert_same(
            &before,
            &snapshot(&dir, &[]),
            &format!(
                "{client}: a write that runs out of space must leave the file and its folder as they were (no temp file)"
            ),
        );
    }
}

/// Runs the fake claude with `args`, as the user would.
fn claude(lab: &Lab, args: &[&str]) {
    let mut cmd = lab.command(&lab.fakebin().join("claude"));
    cmd.args(args);
    lab.run(cmd, Duration::from_secs(10))
        .assert_ok(&format!("claude {}", args.join(" ")));
}

/// Owner's decision: re-pointing and uninstalling touch only claude's user
/// and local scope. A project's `.mcp.json` is the team's (shared, maybe in
/// git): its hypr-computer entry is left byte for byte, and the output says
/// so (names the file).
#[test]
fn a_project_scope_entry_is_left_byte_for_byte_by_the_install_and_the_uninstall() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    fs::write(lab.home().join(".claude.json"), "{}").unwrap();
    let project = lab.home().join("work/team-repo");
    fs::create_dir_all(&project).unwrap();
    let mcp = project.join(".mcp.json");
    let text = "{\n  \"mcpServers\": {\n    \"hypr-computer\": {\"command\": \"/opt/team/hypr-computer-shim\", \"args\": []},\n    \"team-tool\": {\"command\": \"team-mcp\"}\n  }\n}\n";
    fs::write(&mcp, text).unwrap();

    let mut install = bash(
        &lab,
        &checkout_script(),
        &["--yes", "--no-system", "--clients=claude"],
    );
    install.current_dir(&project);
    let ran = lab.run(install, spec40::install::INSTALL_TIMEOUT);

    assert_eq!(
        fs::read_to_string(&mcp).unwrap(),
        text,
        "the install changed the project's .mcp.json\n{}",
        ran.said()
    );
    assert_names(&ran, ".mcp.json");

    let mut uninstall = lab.installer_command(Path::new("bash"));
    uninstall
        .arg(installed_script(&lab))
        .args(["--uninstall", "--yes"])
        .current_dir(&project);
    let ran = lab.run(uninstall, spec40::install::INSTALL_TIMEOUT);

    assert_eq!(
        fs::read_to_string(&mcp).unwrap(),
        text,
        "the uninstall changed the project's .mcp.json\n{}",
        ran.said()
    );
    assert_names(&ran, ".mcp.json");
}

/// hypr-computer in both claude's local and user scope, and the add fails:
/// the installer puts back only what it removed, so both entries are as they
/// were (the user-scope one isn't removed in the local one's place).
#[test]
fn a_failed_add_keeps_both_a_local_and_a_user_scope_entry() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    fs::write(lab.home().join(".claude.json"), "{}").unwrap();
    lab.claude_add("hypr-computer", &["/opt/user/hypr-computer-shim"]);
    claude(
        &lab,
        &[
            "mcp",
            "add",
            "--scope",
            "local",
            "hypr-computer",
            "--",
            "/opt/local/hypr-computer-shim",
            "--local",
        ],
    );
    let had = snapshot(&lab.state().join("claude"), &[]);
    claude_add_fails(&lab);

    let ran = lab.install(&["--yes", "--no-system", "--clients=claude"]);

    assert_eq!(
        snapshot(&lab.state().join("claude"), &[]),
        had,
        "a failed add must leave claude's local and user hypr-computer entries as they were\n{}",
        ran.said()
    );
    assert_names(&ran, "claude");
}

/// A user-scope hypr-computer that is an http (or sse) server, which `claude
/// mcp get` shows with no command: the installer can't put it back as it
/// was, so it never removes it.
#[test]
fn a_user_scope_http_entry_is_never_removed() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    fs::write(lab.home().join(".claude.json"), "{}").unwrap();
    claude(
        &lab,
        &[
            "mcp",
            "add",
            "--transport",
            "http",
            "--scope",
            "user",
            "hypr-computer",
            "https://mcp.example.com/hypr",
        ],
    );
    let had = lab.claude_server("hypr-computer");

    let ran = lab.install(&["--yes", "--no-system", "--clients=claude"]);

    assert_eq!(
        lab.claude_server("hypr-computer"),
        had,
        "the user's http hypr-computer server was removed or changed\n{}",
        ran.said()
    );
}
