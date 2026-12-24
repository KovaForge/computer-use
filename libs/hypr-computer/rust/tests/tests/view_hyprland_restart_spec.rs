//! #69: the live views keep working after Hyprland restarts, with no restart
//! of the daemon.
//!
//! A restarted Hyprland is a new instance: a new `HYPRLAND_INSTANCE_SIGNATURE`,
//! and a new instance dir, `$XDG_RUNTIME_DIR/hypr/<signature>/`, beside the
//! Wayland socket, holding its IPC socket `.socket.sock` and `hyprland.lock`
//! (its pid, then its Wayland socket's name). The old instance's dir is gone
//! if it exited, or left behind, with a socket nothing listens on, if it
//! crashed. The daemon's environment still names the old instance.
//!
//! So the daemon must not trust the signature it started with for ever: when
//! the instance it knows doesn't answer (its socket is gone or refuses), it
//! finds the live one in that `hypr/` dir (the instance whose IPC socket
//! answers, or whose lock names a live process with the daemon's Wayland
//! socket), and asks that one. The fake desktop here keeps its Wayland socket
//! path across the restart, as Hyprland does.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

use std::thread;
use std::time::{Duration, Instant};

use support::hyprland::{End, PLACE_VIEWS, SHOW_VIEWS};
use support::{Daemon, Desktop, Env, Shim, TIMEOUT, hypr_computer};

/// What the restarted Hyprland is called.
const NEW_SIGNATURE: &str = "fake-hyprland-restarted";

/// An agent called `name`, its screen ready.
fn agent(env: &Env, name: &str) -> Shim {
    let mut shim = Shim::start(env);
    shim.initialize_as(name);
    shim.screenshot();
    shim
}

/// Waits until the desktop has a view titled `title`.
fn wait_for_view(desktop: &mut Desktop, daemon: &Daemon, title: &str) {
    let end = Instant::now() + TIMEOUT;
    loop {
        let views = desktop.views();
        if views.iter().any(|v| v.title == title) {
            return;
        }
        assert!(
            Instant::now() < end,
            "no view {title:?} on the desktop after Hyprland restarted; views: {views:?}\n\
             Hyprland got: {:?}\ndaemon log:\n{}",
            desktop.hyprland.view_requests(),
            daemon.log()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// An agent's view opens; Hyprland restarts, ending as `end` says; the next
/// agent's view opens on the desktop, placed by the new Hyprland.
fn the_next_view_opens_after_hyprland(end: End) {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let daemon = Daemon::start_on(&env, &desktop);
    let _first = agent(&env, "agent-1");
    wait_for_view(&mut desktop, &daemon, "agent-1 (session 1)");

    let old = desktop.restart_hyprland(end, NEW_SIGNATURE);
    let asked_before = old.view_requests();

    let _second = agent(&env, "agent-2");
    wait_for_view(&mut desktop, &daemon, "agent-2 (session 2)");
    let log = daemon.log();
    assert!(
        !log.contains("session 2: no live view"),
        "session 2's view was refused:\n{log}"
    );
    // Placed first, by the Hyprland that is running now.
    assert_eq!(
        desktop.hyprland.view_requests().first().map(String::as_str),
        Some(PLACE_VIEWS),
        "the new Hyprland wasn't asked to place the view first:\n{log}"
    );
    assert_eq!(
        old.view_requests(),
        asked_before,
        "the old Hyprland can't have been asked anything"
    );
}

#[test]
fn the_next_view_opens_after_hyprland_exits_and_starts_again() {
    the_next_view_opens_after_hyprland(End::Exit);
}

#[test]
fn the_next_view_opens_after_hyprland_crashes_and_starts_again() {
    the_next_view_opens_after_hyprland(End::Crash);
}

#[test]
fn watch_after_hyprland_restarts_reopens_the_views_through_the_new_instance() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let daemon = Daemon::start_on(&env, &desktop);
    let _first = agent(&env, "agent-1");
    wait_for_view(&mut desktop, &daemon, "agent-1 (session 1)");

    desktop.restart_hyprland(End::Crash, NEW_SIGNATURE);
    let end = Instant::now() + TIMEOUT;
    while !daemon.log().contains("the live view closed") {
        assert!(Instant::now() < end, "{}", daemon.log());
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(desktop.views(), []);

    let watch = hypr_computer(&env, &["watch"]);
    assert!(
        watch.success,
        "`hypr-computer watch` after Hyprland restarted: {}{}\ndaemon log:\n{}",
        watch.stdout,
        watch.stderr,
        daemon.log()
    );
    wait_for_view(&mut desktop, &daemon, "agent-1 (session 1)");
    let asked = desktop.hyprland.view_requests();
    assert!(
        asked.contains(&PLACE_VIEWS.to_owned()) && asked.contains(&SHOW_VIEWS.to_owned()),
        "the new Hyprland wasn't asked to place and show the views: {asked:?}"
    );
}
