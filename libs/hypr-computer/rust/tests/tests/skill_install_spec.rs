//! #239: the built-in `hypr-computer` agent skill (`skills/hypr-computer/SKILL.md`),
//! `hypr-computer skill [print|path|install|uninstall]`, and transactional
//! install/uninstall of skill files and symlinks in `install.sh`.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

#[path = "../spec170/mod.rs"]
mod spec170;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use spec40::{Lab, repo};
use spec170::{installed_script, uninstall_with};

fn run_cli(lab: &Lab, program: &Path, args: &[&str]) -> spec40::Ran {
    let mut cmd = lab.command(program);
    cmd.args(args);
    lab.run(cmd, Duration::from_secs(20))
}

fn repo_skill_md() -> String {
    fs::read_to_string(repo().join("skills/hypr-computer/SKILL.md")).unwrap()
}

#[test]
fn skill_print_outputs_embedded_skill_md_with_all_tools() {
    let lab = Lab::new();
    let dir = lab.binaries("lib", &[], &[]);
    let cli = dir.join("hypr-computer");
    let expected = repo_skill_md();

    for args in [&["skill"][..], &["skill", "print"][..]] {
        let ran = run_cli(&lab, &cli, args);
        ran.assert_ok(&format!("hypr-computer {}", args.join(" ")));
        assert_eq!(
            ran.stdout,
            expected,
            "hypr-computer {} must print SKILL.md byte for byte",
            args.join(" ")
        );
    }

    assert!(expected.starts_with("---\nname: hypr-computer\n"));
    for tool in [
        "screenshot",
        "launch_app",
        "click",
        "move",
        "type",
        "key",
        "scroll",
        "drag",
        "open_url",
        "save_workflow",
        "run_workflow",
        "forget_workflow",
        "controls",
        "read_screen",
        "press_control",
        "release_screen",
        "downloads",
        "wait_for",
        "request_takeover",
        "read_clipboard",
        "tabs",
        "tab",
        "windows",
        "focus_window",
        "batch",
    ] {
        assert!(
            expected.contains(&format!("`{tool}`")),
            "SKILL.md must document tool `{tool}`"
        );
    }
}

#[test]
fn skill_path_resolves_symlinks_to_exe_dir() {
    let lab = Lab::new();
    let dir = lab.binaries("lib", &[], &[]);
    let expected = fs::canonicalize(&dir)
        .unwrap()
        .join("skills/hypr-computer/SKILL.md");

    let direct = run_cli(&lab, &dir.join("hypr-computer"), &["skill", "path"]);
    direct.assert_ok("hypr-computer skill path");
    assert_eq!(direct.stdout.trim(), expected.to_string_lossy());

    let bin = lab.home().join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    let link = bin.join("hypr-computer");
    std::os::unix::fs::symlink(dir.join("hypr-computer"), &link).unwrap();

    let via_link = run_cli(&lab, &link, &["skill", "path"]);
    via_link.assert_ok("symlinked hypr-computer skill path");
    assert_eq!(via_link.stdout.trim(), expected.to_string_lossy());
}

#[test]
fn skill_install_and_uninstall_manage_links_and_preserve_user_skills() {
    let lab = Lab::new();
    let dir = lab.binaries("lib", &[], &[]);
    let cli = dir.join("hypr-computer");
    let home = lab.home();

    // Present clients: claude (with user-owned skill), codex, gemini + antigravity.
    // Absent clients: cursor, opencode (must not be created).
    let custom_skill = home.join(".claude/skills/hypr-computer/SKILL.md");
    fs::create_dir_all(custom_skill.parent().unwrap()).unwrap();
    fs::write(&custom_skill, "# my custom hypr-computer skill\n").unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();

    let install_ran = run_cli(&lab, &cli, &["skill", "install"]);
    install_ran.assert_ok("hypr-computer skill install");

    let skill_dir = fs::canonicalize(&dir).unwrap().join("skills/hypr-computer");
    let skill_file = skill_dir.join("SKILL.md");
    assert_eq!(fs::read_to_string(&skill_file).unwrap(), repo_skill_md());
    let mode = fs::metadata(&skill_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o644, "SKILL.md mode was {mode:o}");

    for rel in [
        ".agents/skills/hypr-computer",
        ".codex/skills/hypr-computer",
        ".gemini/skills/hypr-computer",
        ".gemini/config/skills/hypr-computer",
    ] {
        let link = home.join(rel);
        assert!(
            fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()),
            "{rel} should be a symlink\n{}",
            install_ran.said()
        );
        assert_eq!(fs::read_link(&link).unwrap(), skill_dir);
    }

    assert!(
        !home.join(".cursor").exists(),
        "absent client .cursor must not be created"
    );
    assert!(
        !home.join(".config/opencode").exists(),
        "absent client .config/opencode must not be created"
    );
    assert!(
        !fs::symlink_metadata(home.join(".claude/skills/hypr-computer"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "user-owned skill dir must not be replaced by a symlink"
    );
    assert_eq!(
        fs::read_to_string(&custom_skill).unwrap(),
        "# my custom hypr-computer skill\n"
    );

    let uninstall_ran = run_cli(&lab, &cli, &["skill", "uninstall"]);
    uninstall_ran.assert_ok("hypr-computer skill uninstall");

    for rel in [
        ".agents/skills/hypr-computer",
        ".agents/skills",
        ".agents",
        ".codex/skills/hypr-computer",
        ".codex/skills",
        ".gemini/skills/hypr-computer",
        ".gemini/skills",
        ".gemini/config/skills/hypr-computer",
        ".gemini/config/skills",
    ] {
        assert!(
            fs::symlink_metadata(home.join(rel)).is_err(),
            "{rel} should be cleaned up by skill uninstall\n{}",
            uninstall_ran.said()
        );
    }
    assert_eq!(
        fs::read_to_string(&custom_skill).unwrap(),
        "# my custom hypr-computer skill\n",
        "user-owned skill must stay after skill uninstall"
    );
}

#[test]
fn fresh_install_installs_skill_links_present_clients_and_preserves_user_skills() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    let home = lab.home();

    // Present: gemini (with user-owned skill) and cursor. Absent: codex, opencode, claude.
    let user_skill = home.join(".gemini/skills/hypr-computer/SKILL.md");
    fs::create_dir_all(user_skill.parent().unwrap()).unwrap();
    fs::write(&user_skill, "# user owned\n").unwrap();
    fs::create_dir_all(home.join(".cursor")).unwrap();

    let ran = lab.install(&["--yes", "--no-system"]);
    ran.assert_ok("fresh install");

    let lib_skill_dir = lab.lib().join("skills/hypr-computer");
    let lib_skill_file = lib_skill_dir.join("SKILL.md");
    assert_eq!(
        fs::read_to_string(&lib_skill_file).unwrap(),
        repo_skill_md(),
        "install.sh must write $LIB/skills/hypr-computer/SKILL.md"
    );
    let mode = fs::metadata(&lib_skill_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o644, "SKILL.md mode was {mode:o}");

    for rel in [
        ".agents/skills/hypr-computer",
        ".cursor/skills/hypr-computer",
    ] {
        let link = home.join(rel);
        assert!(
            fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()),
            "{rel} must be linked by install.sh\n{}",
            ran.said()
        );
        assert_eq!(fs::read_link(&link).unwrap(), lib_skill_dir);
    }

    assert!(
        !home.join(".codex").exists(),
        "absent .codex must not be created"
    );
    assert!(
        !home.join(".config/opencode").exists(),
        "absent .config/opencode must not be created"
    );
    assert!(
        !home.join(".claude").exists(),
        "absent .claude must not be created"
    );
    assert_eq!(
        fs::read_to_string(&user_skill).unwrap(),
        "# user owned\n",
        "user-owned skill in .gemini/skills/hypr-computer must be preserved"
    );
}

#[test]
fn uninstall_removes_skill_files_and_symlinks_completely() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    let home = lab.home();

    for dir in [
        ".claude",
        ".codex",
        ".config/opencode",
        ".gemini",
        ".gemini/config",
        ".cursor",
    ] {
        fs::create_dir_all(home.join(dir)).unwrap();
    }
    fs::write(home.join(".claude.json"), "{}").unwrap();

    let ran = lab.install(&[
        "--yes",
        "--no-system",
        "--clients=claude,codex,opencode,gemini,antigravity,cursor",
    ]);
    ran.assert_ok("install all clients");

    let all_links = [
        ".agents/skills/hypr-computer",
        ".claude/skills/hypr-computer",
        ".codex/skills/hypr-computer",
        ".config/opencode/skills/hypr-computer",
        ".gemini/skills/hypr-computer",
        ".gemini/config/skills/hypr-computer",
        ".cursor/skills/hypr-computer",
    ];
    for rel in all_links {
        assert!(
            fs::symlink_metadata(home.join(rel)).is_ok_and(|m| m.file_type().is_symlink()),
            "{rel} should exist after install\n{}",
            ran.said()
        );
    }

    let un = uninstall_with(&lab, &installed_script(&lab), &["--yes"]);
    un.assert_ok("uninstall");

    assert!(!lab.lib().exists(), "$LIB must be removed");
    for rel in all_links {
        assert!(
            fs::symlink_metadata(home.join(rel)).is_err(),
            "{rel} must be removed by uninstall\n{}",
            un.said()
        );
    }
    for empty_dir in [
        ".agents/skills",
        ".agents",
        ".claude/skills",
        ".codex/skills",
        ".config/opencode/skills",
        ".gemini/skills",
        ".gemini/config/skills",
        ".cursor/skills",
    ] {
        assert!(
            !home.join(empty_dir).exists(),
            "{empty_dir} should be removed when empty\n{}",
            un.said()
        );
    }
}

#[test]
fn help_lists_skill_and_unknown_skill_arg_is_usage_error() {
    let lab = Lab::new();
    let dir = lab.binaries("lib", &[], &[]);
    let cli = dir.join("hypr-computer");

    let help = run_cli(&lab, &cli, &["--help"]);
    help.assert_ok("hypr-computer --help");
    assert!(
        help.lines().iter().any(|l| l.starts_with("skill ")),
        "help must list skill subcommand\n{}",
        help.said()
    );

    let bad = run_cli(&lab, &cli, &["skill", "bogus"]);
    assert_eq!(bad.code, Some(2), "{}", bad.said());
}

#[test]
fn plugin_json_declares_skills_dir() {
    let text = fs::read_to_string(repo().join(".claude-plugin/plugin.json")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["skills"].as_str(), Some("./skills/"));
    assert!(repo().join("skills/hypr-computer/SKILL.md").is_file());
}
