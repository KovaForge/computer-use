//! #140 (#39's safety rules): `hypr-computer stop` and `resume`, with no
//! daemon running, fail plainly and change nothing. Without a daemon no
//! agent is working, so there is nothing to stop; a command that seemed to
//! work would let the user think they had stopped an agent. Uses #28's
//! helpers (spec28/).
//!
//! The interface these tests assume: each of `stop`, `resume`, `stop
//! <agent>` and `resume <agent>`, with no daemon (none ever started, or one
//! that died and left its control socket behind), exits non-zero and says on
//! stderr that the daemon isn't running ("daemon" and "not running", or
//! "isn't running"). Nothing is left in force: a daemon that starts later
//! serves its agents, stopped by no one.
#![forbid(unsafe_code)]

#[path = "../spec28/mod.rs"]
mod spec28;

use std::fs;
use std::os::unix::net::UnixListener;

use spec28::{Daemon, Env, Shim, hypr_computer};

const COMMANDS: [&[&str]; 4] = [
    &["stop"],
    &["resume"],
    &["stop", "alpha"],
    &["resume", "alpha"],
];

/// Fails the test unless every command fails plainly.
#[track_caller]
fn each_fails_saying_no_daemon(env: &Env, when: &str) {
    for args in COMMANDS {
        let ran = hypr_computer(env, args);
        let said = ran.stderr.to_lowercase();
        assert!(
            !ran.success,
            "`hypr-computer {}` with {when} must fail: {ran:?}",
            args.join(" ")
        );
        assert!(
            said.contains("daemon")
                && (said.contains("not running") || said.contains("isn't running")),
            "`hypr-computer {}` with {when} must say the daemon isn't running: {ran:?}",
            args.join(" ")
        );
    }
}

/// Fails the test unless a daemon started now serves an agent called
/// `alpha`: none of the commands before it left a stop in force.
#[track_caller]
fn a_later_daemon_serves_its_agents(env: &Env) {
    let daemon = Daemon::start(env);
    let mut alpha = Shim::start(env, "alpha");
    let reply = alpha.screenshot_once_started();
    assert!(
        !reply.is_error(),
        "a daemon started after `stop` failed must serve its agents; alpha got {}",
        reply.raw
    );
    drop(alpha);
    drop(daemon);
}

#[test]
fn stop_and_resume_with_no_daemon_fail_and_change_nothing() {
    let env = Env::new();
    each_fails_saying_no_daemon(&env, "no daemon ever started");
    a_later_daemon_serves_its_agents(&env);
}

/// A daemon that died (killed, crashed) can leave its control socket
/// behind: nothing listens on it, and the commands must say so, not hang or
/// claim to have stopped anything.
#[test]
fn stop_and_resume_with_a_dead_daemons_socket_fail_and_change_nothing() {
    let env = Env::new();
    let dir = env.runtime_dir().join("hypr-computer");
    fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("control.sock");
    drop(UnixListener::bind(&socket).unwrap());
    assert!(socket.exists(), "the stale socket wasn't left behind");

    each_fails_saying_no_daemon(&env, "a dead daemon's control socket left behind");
    fs::remove_file(&socket).unwrap();
    a_later_daemon_serves_its_agents(&env);
}
