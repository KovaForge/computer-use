//! #40: `hypr-computer update [ARGS...]` runs `bash <dir>/install.sh --update
//! ARGS...`, `<dir>` the folder of the CLI's own executable (symlinks
//! resolved), and exits with its status. Interface: tests/install/README.md,
//! "Layer 4".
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

fn update(lab: &Lab, program: &Path, args: &[&str]) -> spec40::Ran {
    let mut cmd = lab.command(program);
    cmd.arg("update").args(args);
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
fn update_runs_the_installer_next_to_the_cli_with_its_arguments() {
    let lab = Lab::new();
    let dir = lib(&lab);

    let ran = update(
        &lab,
        &dir.join("hypr-computer"),
        &["--ref=v1.2.3", "--no-system"],
    );

    assert_eq!(
        ran.code,
        Some(3),
        "update exits with the installer's status\n{}",
        ran.said()
    );
    assert_eq!(recorded(&lab), ["--update", "--ref=v1.2.3", "--no-system"]);
}

#[test]
fn through_the_link_on_path_it_runs_the_installer_the_link_points_at() {
    let lab = Lab::new();
    let dir = lib(&lab);
    let bin = lab.home().join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(dir.join("hypr-computer"), bin.join("hypr-computer")).unwrap();

    let ran = update(&lab, &bin.join("hypr-computer"), &[]);

    assert_eq!(ran.code, Some(3), "{}", ran.said());
    assert_eq!(recorded(&lab), ["--update"]);
}

#[test]
fn without_an_installer_it_says_how_to_reinstall() {
    let lab = Lab::new();
    let dir = lab.binaries("lib", &[], &[]);

    let ran = update(&lab, &dir.join("hypr-computer"), &[]);

    assert!(!ran.success(), "{}", ran.said());
    assert!(
        ran.lines()
            .iter()
            .any(|l| l.contains("curl -fsSL malik-na.github.io/hypr-computer | bash")),
        "it names the install command\n{}",
        ran.said()
    );
}
