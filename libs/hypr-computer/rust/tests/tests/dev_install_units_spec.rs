//! #35: the developer install gives the daemon a systemd user socket and
//! service, so it starts on the first agent connection and again after a
//! crash. Written from the spec alone; spec35/ says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec35/mod.rs"]
mod spec35;

use std::path::PathBuf;
use std::process::Command;

use spec35::World;
use spec35::units::expand;

fn installed() -> World {
    let world = World::new();
    world.install().assert_ok("the install");
    world
}

fn octal(value: Option<String>) -> Option<u32> {
    value.map(|v| u32::from_str_radix(&v, 8).unwrap_or(u32::MAX))
}

#[test]
fn the_socket_listens_where_the_shim_connects_and_only_the_user_can_open_it() {
    let world = installed();
    let (socket, _) = world.units();
    let streams = socket.values("Socket", "ListenStream");
    assert_eq!(
        streams.len(),
        1,
        "hypr-computer.socket must listen on one socket, the daemon's: {streams:?}"
    );
    let path = expand(&streams[0], &world.home(), &world.env.runtime_dir());
    assert_eq!(
        PathBuf::from(&path),
        world.env.socket(),
        "ListenStream={} isn't where the shim connects, %t/hypr-computer/daemon.sock",
        streams[0]
    );
    assert_eq!(
        octal(socket.value("Socket", "SocketMode")),
        Some(0o600),
        "the daemon's socket must be the user's only: SocketMode=0600"
    );
    assert_eq!(
        octal(socket.value("Socket", "DirectoryMode")),
        Some(0o700),
        "systemd makes the daemon's dir before the daemon runs; it must be the user's only: DirectoryMode=0700"
    );
    assert!(
        socket
            .values("Install", "WantedBy")
            .iter()
            .any(|w| w.split_whitespace().any(|t| t == "sockets.target")),
        "hypr-computer.socket must be wanted by sockets.target, so it listens at every login"
    );
}

#[test]
fn the_service_runs_the_installed_daemon_and_restarts_it_after_a_crash() {
    let world = installed();
    let (socket, service) = world.units();
    let activates = socket
        .value("Socket", "Service")
        .unwrap_or_else(|| "hypr-computer.service".to_owned());
    assert_eq!(activates, "hypr-computer.service");

    let exec = service.values("Service", "ExecStart");
    assert_eq!(exec.len(), 1, "one ExecStart=, the daemon: {exec:?}");
    let program = exec[0]
        .trim_start_matches(['@', '-', ':', '+', '!'])
        .split_whitespace()
        .next()
        .map(|p| expand(p, &world.home(), &world.env.runtime_dir()))
        .unwrap_or_default();
    assert_eq!(
        PathBuf::from(&program),
        world.installed("hypr-computer-daemon"),
        "ExecStart= must run the installed daemon"
    );

    let restart = service.value("Service", "Restart").unwrap_or_default();
    assert!(
        ["on-failure", "on-abnormal", "always"].contains(&restart.as_str()),
        "Restart={restart}: the daemon must be started again after a crash"
    );
    let kind = service.value("Service", "Type").unwrap_or_default();
    assert!(
        ["", "simple", "exec"].contains(&kind.as_str()),
        "Type={kind}: the daemon neither forks nor tells systemd it's ready, so it's a plain service"
    );
    assert!(
        !service.has_section("Install"),
        "hypr-computer.service has an [Install] section: only the socket may start it, on the first agent connection"
    );
}

#[test]
fn systemd_accepts_both_units() {
    let world = installed();
    let out = Command::new("systemd-analyze")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", world.home())
        .env("XDG_RUNTIME_DIR", world.env.runtime_dir())
        .args(["--user", "verify"])
        .arg(world.socket_unit())
        .arg(world.service_unit())
        .output()
        .unwrap_or_else(|e| {
            panic!("can't run systemd-analyze ({e}); these tests need systemd's tools")
        });
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "systemd-analyze verify refuses the units:\n{said}"
    );
    let complaints: Vec<&str> = said
        .lines()
        .filter(|l| l.contains("hypr-computer"))
        .collect();
    assert!(
        complaints.is_empty(),
        "systemd-analyze verify warns about the units:\n{}",
        complaints.join("\n")
    );
}

#[test]
fn only_the_socket_is_enabled_and_systemd_is_asked_as_the_user() {
    let world = installed();
    let calls = world.systemctl_calls();
    let shown = format!("{calls:?}");
    for call in &calls {
        assert!(
            call.iter().any(|a| a == "--user"),
            "systemctl {call:?} isn't asked of the user's own systemd (--user): {shown}"
        );
        assert!(
            !call.iter().any(|a| a.starts_with("hypr-computer.service")),
            "the install asks systemctl {call:?}: it must leave the service to the socket, \
             so the daemon starts on the first agent connection"
        );
    }
    let names_socket = |c: &Vec<String>| c.iter().any(|a| a == "hypr-computer.socket");
    let enabled = calls
        .iter()
        .position(|c| c.iter().any(|a| a == "enable") && names_socket(c));
    let Some(enabled) = enabled else {
        panic!("the install never enables hypr-computer.socket: {shown}")
    };
    let started = calls[enabled].iter().any(|a| a == "--now")
        || calls[enabled..]
            .iter()
            .any(|c| c.iter().any(|a| a == "start" || a == "restart") && names_socket(c));
    assert!(
        started,
        "the install enables hypr-computer.socket but doesn't start it, so it waits for the next login: {shown}"
    );
}
