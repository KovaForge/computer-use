//! #170: `install.sh --uninstall` removes the v1.0 install — the socket and
//! service, the units, the binaries and the whole lib dir, the command's
//! link, the runtime dir, every client's `hypr-computer` server — and keeps
//! saved profiles, the action log, user settings and everything else.
//! Idempotent, works with nothing installed, never sudo. Interface:
//! tests/install/README.md, "170-1: uninstall".
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

#[path = "../spec170/mod.rs"]
mod spec170;

use std::fs;
use std::path::Path;
use std::process::Command;

use spec40::Lab;
use spec40::install::{INSTALL_TIMEOUT, diff as tree_diff, snapshot};
use spec170::{
    CLIENT_FILES, assert_nothing_left, assert_same, checkout_script, clients_parsed, installed,
    installed_script, machine, seed_clients, uninstall_with, user_data,
};

#[test]
fn uninstalling_removes_the_install_and_leaves_the_rest_of_the_home_as_before() {
    let lab = Lab::for_installer();
    seed_clients(&lab);
    user_data(&lab);
    let home_before = snapshot(&lab.home(), &CLIENT_FILES);
    let clients_before = clients_parsed(&lab);
    installed(&lab);
    assert!(
        !lab.processes_under(&lab.home()).is_empty(),
        "the fake systemd runs a daemon on the active socket ({})",
        lab.log("daemon.log").join("\n")
    );
    let calls_before = lab.log("systemctl.log").len();

    let ran = uninstall_with(&lab, &installed_script(&lab), &["--yes"]);

    ran.assert_ok("the uninstall");
    assert_nothing_left(&lab, &ran);
    let after = snapshot(&lab.home(), &CLIENT_FILES);
    let d = tree_diff(&home_before, &after);
    // Empty dirs on the way (~/.local/lib, ~/.config/systemd/user) may stay,
    // and what the daemon wrote in its cache or state while it ran.
    let wrong: Vec<_> = d
        .iter()
        .filter(|l| {
            !(l.starts_with("new: ")
                && (l.ends_with("(dir 755)")
                    // .cache itself too: the GPU screen makes it 0700 for
                    // Mesa's shader cache.
                    || l.starts_with("new: .cache ")
                    || l.starts_with("new: .cache/")
                    || l.starts_with("new: .local/state/")))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "the uninstall changed what was there before the install, or left something:\n{}\n{}",
        d.join("\n"),
        ran.said()
    );
    assert_eq!(
        clients_parsed(&lab),
        clients_before,
        "only the hypr-computer servers may go; every other server and key stays"
    );
    assert_eq!(
        lab.claude_server("other"),
        Some((
            "user".to_owned(),
            vec!["other-mcp".to_owned(), "--x".to_owned()]
        )),
        "claude's other server stays"
    );

    let calls: Vec<Vec<String>> = lab.log("systemctl.log")[calls_before..]
        .iter()
        .map(|l| l.split_whitespace().map(str::to_owned).collect())
        .collect();
    let shown = format!("{calls:?}");
    assert!(
        calls.iter().all(|c| c.iter().any(|a| a == "--user")),
        "systemctl not asked as the user (--user): {shown}"
    );
    let has = |c: &Vec<String>, w: &str| c.iter().any(|a| a == w);
    assert!(
        calls
            .iter()
            .any(|c| has(c, "disable") && has(c, "hypr-computer.socket")),
        "the uninstall must disable hypr-computer.socket: {shown}"
    );
    assert!(
        calls.iter().any(|c| has(c, "hypr-computer.service")
            && (has(c, "stop") || (has(c, "disable") && has(c, "--now")))),
        "the uninstall must stop hypr-computer.service: {shown}"
    );
    assert_eq!(
        lab.forbidden_calls(),
        Vec::<String>::new(),
        "the uninstall ran programs it must not (sudo, Python, uv, other agents' CLIs)"
    );
}

#[test]
fn the_command_uninstalls() {
    let lab = Lab::for_installer();
    seed_clients(&lab);
    installed(&lab);

    let mut cmd = lab.installer_command(&lab.home().join(".local/bin/hypr-computer"));
    cmd.args(["uninstall", "--yes"]);
    let ran = lab.run(cmd, INSTALL_TIMEOUT);

    ran.assert_ok("hypr-computer uninstall --yes");
    assert_nothing_left(&lab, &ran);
}

#[test]
fn the_installer_from_the_web_uninstalls_without_downloading() {
    let lab = Lab::for_installer();
    seed_clients(&lab);
    installed(&lab);
    // No release can be downloaded now.
    fs::remove_dir_all(lab.releases()).unwrap();

    let ran = uninstall_with(&lab, &checkout_script(), &["--yes"]);

    ran.assert_ok("install.sh --uninstall --yes");
    assert_nothing_left(&lab, &ran);
}

#[test]
fn profiles_logs_and_settings_in_xdg_dirs_are_kept_and_the_profiles_named() {
    let lab = Lab::for_installer();
    let data = lab.home().join("data");
    let state = lab.home().join("state");
    spec40::install::make_profiles(&data.join("hypr-computer/profiles"));
    fs::create_dir_all(state.join("hypr-computer/log")).unwrap();
    fs::write(state.join("hypr-computer/log/s.jsonl"), "{}\n").unwrap();
    spec170::private_log(&state.join("hypr-computer"));
    user_data(&lab);
    let before = snapshot(
        &lab.home(),
        &[".local/lib", ".local/bin", ".config/systemd"],
    );
    lab.publish("v1.0.0", &[], false, true);
    let xdg = |cmd: &mut Command| {
        cmd.env("XDG_DATA_HOME", &data)
            .env("XDG_STATE_HOME", &state);
    };
    let mut cmd = lab.installer_command(Path::new("bash"));
    xdg(&mut cmd);
    cmd.arg(checkout_script())
        .args(["--yes", "--no-system", "--clients=none"]);
    lab.run(cmd, INSTALL_TIMEOUT).assert_ok("the install");

    let mut cmd = lab.installer_command(Path::new("bash"));
    xdg(&mut cmd);
    cmd.arg(installed_script(&lab))
        .args(["--uninstall", "--yes"]);
    let ran = lab.run(cmd, INSTALL_TIMEOUT);

    ran.assert_ok("the uninstall");
    let after = snapshot(
        &lab.home(),
        &[".local/lib", ".local/bin", ".config/systemd"],
    );
    let lost: Vec<_> = tree_diff(&before, &after)
        .into_iter()
        .filter(|l| !l.starts_with("new: "))
        .collect();
    assert!(
        lost.is_empty(),
        "saved profiles (both places), the action logs and the settings must stay, byte for byte:\n{}",
        lost.join("\n")
    );
    let profiles = data.join("hypr-computer/profiles");
    assert!(
        ran.lines()
            .iter()
            .any(|l| l.contains(&*profiles.to_string_lossy())),
        "the uninstall names where the kept profiles are\n{}",
        ran.said()
    );
}

#[test]
fn with_nothing_installed_it_succeeds_and_changes_nothing() {
    let lab = Lab::for_installer();
    seed_clients(&lab);
    user_data(&lab);
    // The user's own program of that name is not the install's link.
    spec40::write_script(
        &lab.home().join(".local/bin/hypr-computer"),
        "#!/bin/sh\necho mine\n",
    );
    let before = machine(&lab, &[]);

    let ran = uninstall_with(&lab, &checkout_script(), &["--yes"]);

    ran.assert_ok("an uninstall with nothing installed");
    assert_same(&before, &machine(&lab, &[]), "it changed the machine");
    assert_eq!(lab.forbidden_calls(), Vec::<String>::new());
}

#[test]
fn uninstalling_twice_works_and_the_second_changes_nothing() {
    let lab = Lab::for_installer();
    seed_clients(&lab);
    user_data(&lab);
    installed(&lab);
    uninstall_with(&lab, &installed_script(&lab), &["--yes"]).assert_ok("the first uninstall");
    let before = machine(&lab, &[]);

    let ran = uninstall_with(&lab, &checkout_script(), &["--yes"]);

    ran.assert_ok("the second uninstall");
    assert_same(
        &before,
        &machine(&lab, &[]),
        "the second uninstall changed the machine",
    );
}

#[test]
fn a_client_file_with_comments_is_left_alone_named_and_the_rest_removed() {
    let lab = Lab::for_installer();
    seed_clients(&lab);
    installed(&lab);
    let commented = format!(
        "{{\n  // mine\n  \"mcpServers\": {{\n    \"hypr-computer\": {{\"command\": \"{}\"}}\n  }}\n}}\n",
        lab.shim()
    );
    fs::write(lab.gemini_config(), &commented).unwrap();

    let ran = uninstall_with(&lab, &installed_script(&lab), &["--yes"]);

    assert_eq!(
        ran.code,
        Some(1),
        "something couldn't be removed: exit 1\n{}",
        ran.said()
    );
    assert_eq!(
        fs::read_to_string(lab.gemini_config()).unwrap(),
        commented,
        "a file it can't read safely is left byte for byte"
    );
    assert!(
        ran.lines()
            .iter()
            .any(|l| l.contains(&*lab.gemini_config().to_string_lossy())),
        "it names the file left alone\n{}",
        ran.said()
    );
    assert!(
        !lab.lib().exists(),
        "the rest is still removed\n{}",
        ran.said()
    );
    for client in ["claude", "codex", "opencode", "cursor"] {
        assert_eq!(lab.entry(client), None, "{client} still has hypr-computer");
    }
}

#[test]
fn a_lazy_mise_shim_of_claude_is_never_run() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    lab.install(&["--yes", "--no-system", "--clients=none"])
        .assert_ok("the install");
    fs::remove_file(lab.fakebin().join("claude")).unwrap();
    let shims = lab.env.path("mise/shims");
    fs::create_dir_all(&shims).unwrap();
    fs::copy(spec40::fakes().join("forbidden"), shims.join("claude")).unwrap();
    fs::write(lab.home().join(".claude.json"), "{}").unwrap();

    let mut cmd = lab.installer_command(Path::new("bash"));
    cmd.env("PATH", format!("{}:{}", shims.display(), lab.path()))
        .arg(installed_script(&lab))
        .args(["--uninstall", "--yes"]);
    let ran = lab.run(cmd, INSTALL_TIMEOUT);

    ran.assert_ok("the uninstall");
    assert!(!lab.lib().exists(), "{}", ran.said());
    assert_eq!(
        lab.forbidden_calls(),
        Vec::<String>::new(),
        "a mise shim downloads the whole agent when run; ask `mise which` first"
    );
}

#[test]
fn without_yes_and_no_terminal_it_changes_nothing() {
    let lab = Lab::for_installer();
    seed_clients(&lab);
    installed(&lab);
    let before = machine(&lab, &[]);

    // setsid: no controlling terminal to ask on.
    let mut cmd = lab.installer_command(Path::new("setsid"));
    cmd.args(["-w", "bash"])
        .arg(installed_script(&lab))
        .arg("--uninstall");
    let ran = lab.run(cmd, INSTALL_TIMEOUT);

    assert_eq!(ran.code, Some(1), "{}", ran.said());
    assert!(
        ran.lines().iter().any(|l| l.contains("--yes")),
        "it says to re-run with --yes\n{}",
        ran.said()
    );
    assert_same(
        &before,
        &machine(&lab, &[]),
        "it changed the machine unasked",
    );
}

#[test]
fn a_dry_run_changes_nothing() {
    let lab = Lab::for_installer();
    seed_clients(&lab);
    installed(&lab);
    let before = machine(&lab, &[]);

    let ran = uninstall_with(&lab, &installed_script(&lab), &["--yes", "--dry-run"]);

    ran.assert_ok("a dry run");
    assert_same(
        &before,
        &machine(&lab, &[]),
        "a dry run changed the machine",
    );
    assert!(lab.env.socket().exists(), "a dry run stopped the socket");
}

#[test]
fn another_option_with_uninstall_is_a_usage_error() {
    let lab = Lab::for_installer();
    installed(&lab);
    let before = machine(&lab, &[]);

    let ran = uninstall_with(&lab, &installed_script(&lab), &["--yes", "--ref=v1.0.0"]);

    assert_eq!(ran.code, Some(2), "{}", ran.said());
    assert_same(
        &before,
        &machine(&lab, &[]),
        "a usage error changed the machine",
    );
}
