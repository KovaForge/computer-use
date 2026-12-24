//! #40: the v1.0 installer, a fresh install: the release's binaries for this
//! machine, the systemd socket, the self-check, the command on PATH, with no
//! Python, uv, Rust toolchain, gh or sudo. Saved profiles and user settings
//! are never touched. Interface: tests/install/README.md, "Layer 3".
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use spec40::install::{diff, make_profiles, snapshot};
use spec40::{BINARIES, Lab, check, workspace_version};

const READY: &str = "hypr-computer is ready.";

#[test]
fn a_fresh_install_puts_the_tagged_release_in_place() {
    let lab = Lab::for_installer();
    let release = lab.publish("v1.0.0", &[], false, false);
    // `latest` is another release: --ref must win.
    lab.publish("v1.0.1", &[], true, true);

    let ran = lab.install(&["--yes", "--no-system", "--clients=none", "--ref=v1.0.0"]);
    ran.assert_ok("the install");

    for bin in BINARIES.iter().copied().chain(["install.sh"]) {
        let installed = lab.lib().join(bin);
        assert_eq!(
            fs::read(&installed).ok(),
            Some(fs::read(release.join(bin)).unwrap()),
            "{} must be v1.0.0's {bin}, byte for byte",
            installed.display()
        );
        if bin != "install.sh" {
            let mode = fs::metadata(&installed).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755, "{bin} has mode {mode:o}");
        }
    }
    assert!(
        ran.lines().iter().any(|l| l == READY),
        "the install runs the self-check and shows its lines\n{}",
        ran.said()
    );
    assert_eq!(
        lab.forbidden_calls(),
        Vec::<String>::new(),
        "the install ran programs it must not (Python, uv, a Rust toolchain, gh, sudo, other agents' CLIs)"
    );
}

#[test]
fn without_a_ref_it_installs_the_latest_release() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, false);
    let latest = lab.publish("v1.0.1", &[], true, true);

    lab.install(&["--yes", "--no-system", "--clients=none"])
        .assert_ok("the install");

    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(latest.join("hypr-computer-daemon")).unwrap(),
        "without --ref the installer takes latest/download/"
    );
}

#[test]
fn the_socket_is_enabled_and_the_service_left_to_it() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    lab.install(&["--yes", "--no-system", "--clients=none"])
        .assert_ok("the install");

    let socket = fs::read_to_string(lab.units().join("hypr-computer.socket")).unwrap();
    let service = fs::read_to_string(lab.units().join("hypr-computer.service")).unwrap();
    assert!(
        socket
            .lines()
            .any(|l| l.trim() == "ListenStream=%t/hypr-computer/daemon.sock"),
        "{socket}"
    );
    assert!(
        socket.lines().any(|l| {
            let l = l.trim().to_ascii_lowercase();
            [
                "removeonstop=yes",
                "removeonstop=true",
                "removeonstop=on",
                "removeonstop=1",
            ]
            .contains(&l.as_str())
        }),
        "the socket unit must say RemoveOnStop=yes, or a stale daemon.sock stays after it stops\n{socket}"
    );
    let daemon = lab.lib().join("hypr-computer-daemon");
    assert!(
        service.lines().any(|l| {
            let l = l.trim();
            l == "ExecStart=%h/.local/lib/hypr-computer/hypr-computer-daemon"
                || l == format!("ExecStart={}", daemon.display())
        }),
        "the service must run the installed daemon\n{service}"
    );
    assert!(
        lab.enabled("hypr-computer.socket"),
        "{:?}",
        lab.systemctl_calls()
    );
    for call in lab.systemctl_calls() {
        assert!(
            call.iter().any(|w| w == "--user"),
            "systemctl without --user: {call:?}"
        );
        let verb = call
            .iter()
            .find(|w| !w.starts_with('-'))
            .cloned()
            .unwrap_or_default();
        assert!(
            !(["start", "enable", "restart"].contains(&verb.as_str())
                && call.iter().any(|w| w == "hypr-computer.service")),
            "only the socket starts the service: {call:?}"
        );
    }
}

#[test]
fn the_command_on_path_is_the_installed_cli() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    lab.install(&["--yes", "--no-system", "--clients=none"])
        .assert_ok("the install");

    let link = lab.home().join(".local/bin/hypr-computer");
    assert_eq!(
        fs::canonicalize(&link).ok(),
        Some(fs::canonicalize(lab.lib().join("hypr-computer")).unwrap()),
        "~/.local/bin/hypr-computer must lead to the installed CLI"
    );
    let mut cmd = lab.command(&link);
    cmd.arg("version");
    let ran = lab.run(cmd, Duration::from_secs(10));
    ran.assert_ok("hypr-computer version");
    assert_eq!(ran.stdout.trim(), workspace_version());

    let ran = check(&lab, &link, &lab.path());
    assert!(
        ran.success(),
        "the installed check must pass\n{}",
        ran.said()
    );
}

#[test]
fn a_failing_self_check_fails_the_install_and_registers_no_client() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, false);
    lab.publish("v1.0.1", &["hypr-computer-daemon"], false, true);
    fs::create_dir_all(lab.home().join(".gemini")).unwrap();

    let ran = lab.install(&["--yes", "--no-system", "--clients=claude,gemini"]);

    assert!(
        !ran.success(),
        "a failing self-check fails the install\n{}",
        ran.said()
    );
    assert!(
        !ran.checks("FAIL").is_empty(),
        "it shows the FAIL lines\n{}",
        ran.said()
    );
    assert_eq!(
        lab.entry("claude"),
        None,
        "no client is registered with a broken install"
    );
    assert_eq!(
        lab.entry("gemini"),
        None,
        "no client is registered with a broken install"
    );
    assert!(
        lab.lib().join("hypr-computer").is_file(),
        "the install stays, so the user can fix it and re-run"
    );
}

#[test]
fn saved_profiles_and_user_settings_are_not_touched() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    // A #35 developer install's profiles, its settings, its action log.
    make_profiles(&lab.data_dir().join("profiles"));
    let config = lab.home().join(".config/hypr-computer");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.toml"), "[screen]\nwidth = 1440\n").unwrap();
    // The log as the daemon makes it (#34): the user's only, 0700 dirs and
    // 0600 files, since the daemon the install starts makes it so.
    let state = lab.home().join(".local/state/hypr-computer");
    let log = state.join("log");
    fs::create_dir_all(&log).unwrap();
    fs::write(log.join("2026-11-29.jsonl"), "{\"tool\":\"click\"}\n").unwrap();
    for (path, mode) in [
        (&state, 0o700),
        (&log, 0o700),
        (&log.join("2026-11-29.jsonl"), 0o600),
    ] {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    let keep = |lab: &Lab| {
        [
            snapshot(&lab.data_dir(), &[]),
            snapshot(&config, &[]),
            snapshot(&lab.home().join(".local/state/hypr-computer"), &[]),
        ]
    };
    let before = keep(&lab);

    lab.install(&["--yes", "--no-system", "--clients=none"])
        .assert_ok("the install");

    let after = keep(&lab);
    for (b, a) in before.iter().zip(&after) {
        assert_eq!(
            diff(b, a),
            Vec::<String>::new(),
            "the install changed what it must not"
        );
    }
}

#[test]
fn profiles_in_xdg_data_home_are_not_touched() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    let data = lab.env.path("xdg-data");
    make_profiles(&data.join("hypr-computer/profiles"));
    let before = snapshot(&data, &[]);

    let mut cmd = lab.installer_command(std::path::Path::new("bash"));
    cmd.env("XDG_DATA_HOME", &data)
        .arg(spec40::repo().join("install.sh"))
        .args(["--yes", "--no-system", "--clients=none"]);
    lab.run(cmd, spec40::install::INSTALL_TIMEOUT)
        .assert_ok("the install");

    assert_eq!(diff(&before, &snapshot(&data, &[])), Vec::<String>::new());
}
