//! #40: `hypr-computer check`, the self-check the installer and the user run.
//! It checks the install it belongs to (the binaries next to the CLI) and the
//! systemd socket, one PASS/WARN/FAIL line per check, a fix named in each
//! FAIL, exit 1 on any FAIL. Interface: tests/install/README.md, "Layer 2".
//!
//! The user's socket is served by a real daemon the test starts, and the
//! fake `systemctl` (tests/install/fakes) says whether the socket is active.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use spec40::{BROWSERS, Lab, Ran, check, write_script};
use support::Daemon;

const READY: &str = "hypr-computer is ready.";

#[track_caller]
fn assert_passes(ran: &Ran) {
    assert!(ran.success(), "the check must pass\n{}", ran.said());
    assert!(
        ran.checks("FAIL").is_empty(),
        "a passing check has no FAIL line\n{}",
        ran.said()
    );
    assert_eq!(
        ran.stdout
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .map(str::trim),
        Some(READY),
        "a passing check ends with {READY:?}\n{}",
        ran.said()
    );
    for line in ran
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != READY)
    {
        assert!(
            ["PASS ", "WARN ", "FAIL "]
                .iter()
                .any(|k| line.starts_with(k)),
            "each line of the check starts with PASS, WARN or FAIL: {line:?}\n{}",
            ran.said()
        );
    }
    assert!(!ran.checks("PASS").is_empty(), "{}", ran.said());
}

#[track_caller]
fn assert_fails_with(ran: &Ran, needle: &str) {
    assert_eq!(ran.code, Some(1), "the check must exit 1\n{}", ran.said());
    assert!(
        ran.checks("FAIL").iter().any(|l| l.contains(needle)),
        "a FAIL line must name {needle:?}\n{}",
        ran.said()
    );
    assert!(
        !ran.lines().iter().any(|l| l == READY),
        "a failing check must not say it is ready\n{}",
        ran.said()
    );
}

#[test]
fn a_working_install_passes_and_leaves_nothing_running() {
    let lab = Lab::new();
    let _daemon = Daemon::start(&lab.env);
    lab.activate_socket();
    let dir = lab.binaries("lib", &[], &[]);

    let ran = check(&lab, &dir.join("hypr-computer"), &lab.path());

    assert_passes(&ran);
    assert_eq!(
        lab.processes_under(&dir),
        Vec::<u32>::new(),
        "the check left programs of the install running"
    );
}

#[test]
fn run_through_a_link_it_checks_the_install_the_link_points_at() {
    let lab = Lab::new();
    let _daemon = Daemon::start(&lab.env);
    lab.activate_socket();
    let dir = lab.binaries("lib", &[], &[]);
    let bin = lab.home().join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(dir.join("hypr-computer"), bin.join("hypr-computer")).unwrap();

    assert_passes(&check(&lab, &bin.join("hypr-computer"), &lab.path()));
}

#[test]
fn a_missing_or_unrunnable_binary_fails_and_is_named() {
    for name in [
        "hypr-computer-daemon",
        "hypr-computer-shim",
        "hypr-computer-screen",
    ] {
        let lab = Lab::new();
        let _daemon = Daemon::start(&lab.env);
        lab.activate_socket();

        let missing = lab.binaries("missing", &[name], &[]);
        assert_fails_with(
            &check(&lab, &missing.join("hypr-computer"), &lab.path()),
            name,
        );

        let unrunnable = lab.binaries("unrunnable", &[], &[]);
        fs::set_permissions(unrunnable.join(name), fs::Permissions::from_mode(0o644)).unwrap();
        assert_fails_with(
            &check(&lab, &unrunnable.join("hypr-computer"), &lab.path()),
            name,
        );
    }
}

#[test]
fn a_broken_daemon_fails_even_while_a_working_one_serves_the_socket() {
    // After an update the old daemon may still serve the user's agents; the
    // self-check must test the new one, next to the CLI.
    let lab = Lab::new();
    let _old = Daemon::start(&lab.env);
    lab.activate_socket();
    let dir = lab.binaries("lib", &[], &["hypr-computer-daemon"]);

    assert_fails_with(
        &check(&lab, &dir.join("hypr-computer"), &lab.path()),
        "daemon",
    );
}

#[test]
fn a_screen_that_cannot_start_fails() {
    let lab = Lab::new();
    let _daemon = Daemon::start(&lab.env);
    lab.activate_socket();
    let dir = lab.binaries("lib", &[], &["hypr-computer-screen"]);

    assert_fails_with(
        &check(&lab, &dir.join("hypr-computer"), &lab.path()),
        "screen",
    );
}

#[test]
fn an_inactive_socket_fails_and_names_the_command_that_fixes_it() {
    let lab = Lab::new();
    let _daemon = Daemon::start(&lab.env);
    let dir = lab.binaries("lib", &[], &[]);

    assert_fails_with(
        &check(&lab, &dir.join("hypr-computer"), &lab.path()),
        "systemctl --user enable --now hypr-computer.socket",
    );
}

#[test]
fn no_browser_is_a_warning_not_a_failure() {
    let lab = Lab::new();
    let _daemon = Daemon::start(&lab.env);
    lab.activate_socket();
    let dir = lab.binaries("lib", &[], &[]);
    let without = lab.path_without(&BROWSERS);

    let ran = check(&lab, &dir.join("hypr-computer"), &without);
    assert_passes(&ran);
    assert!(
        ran.checks("WARN")
            .iter()
            .any(|l| l.to_lowercase().contains("browser")),
        "with no Chromium-family browser on PATH, a WARN line must say so\n{}",
        ran.said()
    );

    write_script(
        &lab.fakebin().join("chromium"),
        "#!/bin/sh\n[ \"$1\" = --version ] && echo 'Chromium 140.0.0.0 (fake)' && exit 0\nexit 1\n",
    );
    let ran = check(&lab, &dir.join("hypr-computer"), &without);
    assert_passes(&ran);
    assert!(
        !ran.checks("WARN")
            .iter()
            .any(|l| l.to_lowercase().contains("browser")),
        "with chromium on PATH there is nothing to warn about a browser\n{}",
        ran.said()
    );
}
