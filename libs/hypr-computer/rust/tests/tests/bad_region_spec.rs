//! #70: an app can't crash the agent's screen with an invalid `wl_region`.
//!
//! mpv adds a -1x-1 rectangle to a region and sets it as its window's opaque
//! region. The screen must take it, clamping or ignoring the rectangle, and
//! never panic: it stays up, keeps showing the app, and the agent keeps
//! working. The tests run the screen as `cargo test` builds it, a debug
//! build, where an unchecked rectangle trips a debug assertion; a release
//! build must survive it too.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

use std::io::Read;
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use support::app::{self, App, Log};
use support::{Daemon, Env, TIMEOUT, agent, alive};

const RED: [u8; 3] = [0xd0, 0x20, 0x20];
const BLUE: [u8; 3] = [0x20, 0x40, 0xd0];
const GREEN: [u8; 3] = [0x20, 0xc0, 0x40];

/// `hc-test-app --bad-region` on session 1's screen, painted `top` over
/// `bottom`. Returns once it logged "ready" (the screen took its picture) or
/// exited (its connection to the screen broke).
fn bad_region_app(env: &Env, top: [u8; 3], bottom: [u8; 3]) -> (Child, Log) {
    let log = Log::new(env);
    let mut child = env
        .command(&app::program())
        .args(app::args(top, bottom, &log))
        .arg("--bad-region")
        .env("WAYLAND_DISPLAY", env.screen_socket(1))
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let end = Instant::now() + TIMEOUT;
    loop {
        if log.events().iter().any(|e| e["event"] == "ready") {
            return (child, log);
        }
        if child.try_wait().unwrap().is_some() {
            return (child, log);
        }
        assert!(Instant::now() < end, "the app neither got ready nor exited");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn an_app_that_adds_a_minus_one_by_minus_one_region_doesnt_crash_the_screen() {
    let env = Env::new();
    let mut daemon = Daemon::start(&env);
    let mut shim = agent(&env);
    let screen = daemon.screen_pid(1);

    let (mut bad, log) = bad_region_app(&env, RED, BLUE);
    // Give a screen that is going down the time to go.
    thread::sleep(Duration::from_millis(300));
    let exited = bad.try_wait().unwrap();
    let mut why = String::new();
    if exited.is_some()
        && let Some(mut stderr) = bad.stderr.take()
    {
        let _ = stderr.read_to_string(&mut why);
    }
    assert!(
        alive(screen),
        "the screen (pid {screen}) died when an app added a -1x-1 region; the app said {why:?}\n\
         daemon log:\n{}",
        daemon.log()
    );
    assert_eq!(
        exited, None,
        "the app lost its screen after adding a -1x-1 region: {why:?}"
    );
    log.wait_for("ready");
    assert!(
        !daemon.log().contains("session 1 ended"),
        "the session ended:\n{}",
        daemon.log()
    );
    assert!(daemon.is_running());

    // The screen shows the app's picture, and the agent goes on.
    let shot = shim.screenshot();
    assert_eq!(shot.pixel(640, 200), RED, "the top of the app");
    assert_eq!(shot.pixel(640, 600), BLUE, "the bottom of the app");

    // Apps keep opening on it.
    let _app = App::paint(&env, 1, GREEN, GREEN);
    assert_eq!(shim.screenshot().pixel(640, 400), GREEN);
    assert!(alive(screen));

    let _ = bad.kill();
    let _ = bad.wait();
}
