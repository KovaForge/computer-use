//! #40, from #35's live check: when the socket stops for good, no stale
//! `$XDG_RUNTIME_DIR/hypr-computer/daemon.sock`, nor its dir, is left. The
//! fake systemctl plays systemd: it kills the daemon with SIGKILL (systemd
//! owns the socket file) and removes the file only for `RemoveOnStop=yes`.
//! Interface: tests/install/README.md, "The socket's runtime files".
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

use std::path::Path;

use spec40::{Lab, built, repo};

#[test]
fn the_developer_uninstall_leaves_no_socket_or_runtime_dir() {
    let lab = Lab::for_installer();
    let mut cmd = lab.command(Path::new("bash"));
    cmd.arg(repo().join("scripts/dev-install.sh"))
        .arg(format!("--from={}", built().display()));
    lab.run(cmd, spec40::install::INSTALL_TIMEOUT)
        .assert_ok("the developer install");
    assert!(
        lab.env.socket().exists(),
        "the fake systemd started the daemon on the socket ({})",
        lab.log("daemon.log").join("\n")
    );

    let mut cmd = lab.command(Path::new("bash"));
    cmd.arg(repo().join("scripts/dev-install.sh"))
        .arg("--uninstall");
    lab.run(cmd, spec40::install::INSTALL_TIMEOUT)
        .assert_ok("the uninstall");

    assert!(!lab.env.socket().exists(), "a stale daemon.sock was left");
    assert!(
        !lab.runtime_files().exists(),
        "{} was left behind",
        lab.runtime_files().display()
    );
    assert_eq!(
        lab.processes_under(&lab.home()),
        Vec::<u32>::new(),
        "a daemon still runs"
    );
}

#[test]
fn the_developer_install_socket_unit_removes_its_socket_on_stop() {
    let lab = Lab::for_installer();
    let mut cmd = lab.command(Path::new("bash"));
    cmd.arg(repo().join("scripts/dev-install.sh"))
        .arg(format!("--from={}", built().display()));
    lab.run(cmd, spec40::install::INSTALL_TIMEOUT)
        .assert_ok("the developer install");
    let socket = std::fs::read_to_string(lab.units().join("hypr-computer.socket")).unwrap();
    assert!(
        socket
            .lines()
            .any(|l| l.trim().eq_ignore_ascii_case("RemoveOnStop=yes")),
        "{socket}"
    );
}
