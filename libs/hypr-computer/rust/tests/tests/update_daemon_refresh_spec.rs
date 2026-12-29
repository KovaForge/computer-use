//! Updating while `hypr-computer.service` is running must not leave users
//! stuck on the previous daemon binary:
//! - Idle daemon on update -> stopped cleanly so socket activation starts the new binary.
//! - Active session on update -> kept alive with a clear warning (no mid-task kill).
//! - Update with `--restart` -> stops the daemon even when a session is connected.
//! - Failed update rollback -> never stops the running daemon.
//! - Socket-activated daemon -> exits cleanly after its last session ends once its
//!   binary on disk has been replaced, keeping systemd's socket intact.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

use std::fs;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use command_fds::{CommandFdExt, FdMapping};
use spec40::Lab;
use support::{Daemon, Env, Shim, daemon_bin};

fn fake_daemon_pid(lab: &Lab) -> u32 {
    fs::read_to_string(lab.state().join("systemd/daemon.pid"))
        .expect("fake systemd daemon.pid missing")
        .trim()
        .parse()
        .expect("valid daemon pid")
}

fn stopped_service(lab: &Lab) -> bool {
    lab.systemctl_calls().iter().any(|call| {
        call.iter().any(|w| w == "stop") && call.iter().any(|w| w == "hypr-computer.service")
    })
}

fn run_installed_update(lab: &Lab, extra_args: &[&str]) -> spec40::Ran {
    let mut cmd = lab.installer_command(Path::new("bash"));
    cmd.arg(lab.lib().join("install.sh"))
        .arg("--update")
        .args(extra_args);
    lab.run(cmd, spec40::install::INSTALL_TIMEOUT)
}

#[test]
fn update_stops_idle_daemon_so_the_next_connection_runs_the_new_binary() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    lab.install(&["--yes", "--no-system", "--clients=none"])
        .assert_ok("initial install");
    let pid_before = fake_daemon_pid(&lab);
    assert!(
        !stopped_service(&lab),
        "fresh install must not stop hypr-computer.service"
    );

    lab.publish("v1.0.1", &[], true, true);
    let ran = run_installed_update(&lab, &[]);
    ran.assert_ok("update");

    assert!(
        stopped_service(&lab),
        "idle update must stop hypr-computer.service: {:?}\n{}",
        lab.systemctl_calls(),
        ran.said()
    );
    let pid_after = fake_daemon_pid(&lab);
    assert_ne!(
        pid_after, pid_before,
        "a new daemon must be running after update"
    );
    let exe = fs::read_link(format!("/proc/{pid_after}/exe")).unwrap();
    assert_eq!(
        exe,
        lab.lib().join("hypr-computer-daemon"),
        "new daemon must run the newly installed binary, not a deleted one: {exe:?}"
    );
}

#[test]
fn update_leaves_daemon_running_when_an_agent_session_is_active_and_warns() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    lab.install(&["--yes", "--no-system", "--clients=none"])
        .assert_ok("initial install");
    let pid_before = fake_daemon_pid(&lab);

    let mut shim = Shim::start(&lab.env);
    let init = shim.initialize();
    assert_eq!(init["serverInfo"]["name"], "hypr-computer");
    // A session starts with its first tool call (#265).
    shim.screenshot();

    lab.publish("v1.0.1", &[], true, true);
    let ran = run_installed_update(&lab, &[]);
    ran.assert_ok("update with active session");

    assert!(
        !stopped_service(&lab),
        "update without --restart must not kill an active session's daemon: {:?}\n{}",
        lab.systemctl_calls(),
        ran.said()
    );
    assert_eq!(
        fake_daemon_pid(&lab),
        pid_before,
        "running daemon pid must stay unchanged while agent is connected"
    );
    assert!(
        ran.lines()
            .iter()
            .any(|l| l.contains("systemctl --user stop hypr-computer.service")),
        "output must tell the user how to switch immediately:\n{}",
        ran.said()
    );
    // The active agent's connection must still work uninterrupted.
    assert!(
        !shim.tool_names().is_empty(),
        "active agent session must keep working after update"
    );
    drop(shim);
}

#[test]
fn update_with_restart_stops_daemon_even_when_an_agent_is_active() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    lab.install(&["--yes", "--no-system", "--clients=none"])
        .assert_ok("initial install");
    let pid_before = fake_daemon_pid(&lab);

    let mut shim = Shim::start(&lab.env);
    let _ = shim.initialize();
    // A session starts with its first tool call (#265).
    shim.screenshot();

    lab.publish("v1.0.1", &[], true, true);
    let ran = run_installed_update(&lab, &["--restart"]);
    ran.assert_ok("update --restart");

    assert!(
        stopped_service(&lab),
        "--restart must stop hypr-computer.service even with active sessions: {:?}\n{}",
        lab.systemctl_calls(),
        ran.said()
    );
    assert_ne!(
        fake_daemon_pid(&lab),
        pid_before,
        "daemon must be replaced when --restart is passed"
    );
    drop(shim);
}

#[test]
fn failed_update_rollback_does_not_stop_the_running_daemon() {
    let lab = Lab::for_installer();
    lab.publish("v1.0.0", &[], false, true);
    lab.install(&["--yes", "--no-system", "--clients=none"])
        .assert_ok("initial install");
    let pid_before = fake_daemon_pid(&lab);

    lab.publish("v1.0.1", &["hypr-computer-daemon"], true, true);
    let ran = run_installed_update(&lab, &[]);
    assert!(
        !ran.success(),
        "broken release must fail self-check\n{}",
        ran.said()
    );
    assert!(
        !stopped_service(&lab),
        "failed update rollback must not stop the running daemon: {:?}",
        lab.systemctl_calls()
    );
    assert_eq!(fake_daemon_pid(&lab), pid_before);
}

#[test]
fn socket_activated_daemon_exits_cleanly_after_last_session_when_binary_is_replaced() {
    let env = Env::new();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(env.daemon_dir())
        .unwrap();

    // Put the daemon binary in a private bin dir so we can atomically replace it
    // on disk just as `install.sh` does.
    let bin_dir = env.path("bin");
    fs::create_dir(&bin_dir).unwrap();
    let installed_daemon = bin_dir.join("hypr-computer-daemon");
    fs::copy(daemon_bin(), &installed_daemon).unwrap();
    fs::set_permissions(&installed_daemon, fs::Permissions::from_mode(0o755)).unwrap();
    // Copy the sibling `hypr-computer-screen` so sessions can run normally.
    let installed_screen = bin_dir.join("hypr-computer-screen");
    fs::copy(support::bin("hypr-computer-screen"), &installed_screen).unwrap();
    fs::set_permissions(&installed_screen, fs::Permissions::from_mode(0o755)).unwrap();

    let listener: OwnedFd = UnixListener::bind(env.socket()).unwrap().into();
    let mut cmd = Command::new("/bin/sh");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", env.path("home"))
        .env("XDG_RUNTIME_DIR", env.runtime_dir())
        .args(["-c", "export LISTEN_PID=$$ LISTEN_FDS=1; exec \"$0\""])
        .arg(&installed_daemon)
        .fd_mappings(vec![FdMapping {
            parent_fd: listener,
            child_fd: 3,
        }])
        .unwrap();
    let mut daemon = Daemon::spawn(&env, cmd, "daemon.log");
    daemon.wait_for_log("listening on the socket passed by systemd");

    let mut shim = Shim::start(&env);
    let init = shim.initialize();
    assert_eq!(init["serverInfo"]["name"], "hypr-computer");

    // Simulate `install.sh`: copy new binary to a sibling temp file, then atomic rename.
    let staged = bin_dir.join(".hypr-computer-daemon.new");
    fs::copy(daemon_bin(), &staged).unwrap();
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&staged, &installed_daemon).unwrap();

    // While the session is still open, the daemon stays alive and serves requests.
    assert!(
        !shim.tool_names().is_empty(),
        "daemon must stay up while the session is still connected"
    );

    // Once the last session disconnects, the stale socket-activated daemon exits
    // cleanly so the next connection starts the updated binary.
    drop(shim);
    let start = Instant::now();
    let status = daemon.wait_exit(Duration::from_secs(10));
    let Some(status) = status else {
        panic!(
            "stale socket-activated daemon did not exit within 10s after last session closed\n{}",
            daemon.log()
        );
    };
    assert!(
        status.success(),
        "stale daemon should exit cleanly (got {status:?} after {:?})\n{}",
        start.elapsed(),
        daemon.log()
    );
    assert!(
        env.socket().exists(),
        "systemd owns daemon.sock; stale daemon exit must keep it intact"
    );
}
