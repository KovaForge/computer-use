//! #170: `hypr-computer uninstall [ARGS...]` runs `bash <dir>/install.sh
//! --uninstall ARGS...`, `<dir>` the folder of the CLI's own executable
//! (symlinks resolved), and exits with its status, as `update` does.
//! Interface: tests/install/README.md, "170-1: uninstall".
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use spec40::Lab;

/// A lib dir with the CLI and an `install.sh` that records its arguments and
/// exits 3. Its mode is 0644: the CLI runs it with bash.
fn lib(lab: &Lab) -> PathBuf {
    let dir = lab.binaries("lib", &[], &[]);
    let record = lab.env.path("install-args");
    fs::write(
        dir.join("install.sh"),
        format!("printf '%s\\n' \"$@\" > '{}'\nexit 3\n", record.display()),
    )
    .unwrap();
    dir
}

fn run(lab: &Lab, program: &Path, args: &[&str]) -> spec40::Ran {
    let mut cmd = lab.command(program);
    cmd.args(args);
    lab.run(cmd, Duration::from_secs(20))
}

fn recorded(lab: &Lab) -> Vec<String> {
    fs::read_to_string(lab.env.path("install-args"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn uninstall_runs_the_installer_next_to_the_cli_with_its_arguments() {
    let lab = Lab::new();
    let dir = lib(&lab);

    let ran = run(&lab, &dir.join("hypr-computer"), &["uninstall", "--yes"]);

    assert_eq!(
        ran.code,
        Some(3),
        "uninstall exits with the installer's status\n{}",
        ran.said()
    );
    assert_eq!(recorded(&lab), ["--uninstall", "--yes"]);
}

#[test]
fn through_the_link_on_path_it_runs_the_installer_the_link_points_at() {
    let lab = Lab::new();
    let dir = lib(&lab);
    let bin = lab.home().join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(dir.join("hypr-computer"), bin.join("hypr-computer")).unwrap();

    let ran = run(&lab, &bin.join("hypr-computer"), &["uninstall"]);

    assert_eq!(ran.code, Some(3), "{}", ran.said());
    assert_eq!(recorded(&lab), ["--uninstall"]);
}

#[test]
fn without_an_installer_it_names_the_command_that_uninstalls() {
    let lab = Lab::new();
    let dir = lab.binaries("lib", &[], &[]);

    let ran = run(&lab, &dir.join("hypr-computer"), &["uninstall"]);

    assert!(!ran.success(), "{}", ran.said());
    assert!(
        ran.lines()
            .iter()
            .any(|l| l
                .contains("curl -fsSL malik-na.github.io/hypr-computer | bash -s -- --uninstall")),
        "it names the uninstall command\n{}",
        ran.said()
    );
}

#[test]
fn the_help_lists_uninstall() {
    let lab = Lab::new();
    let dir = lab.binaries("lib", &[], &[]);

    let ran = run(&lab, &dir.join("hypr-computer"), &["--help"]);

    ran.assert_ok("hypr-computer --help");
    assert!(
        ran.lines().iter().any(|l| l.starts_with("uninstall")),
        "the help lists uninstall\n{}",
        ran.said()
    );
}
