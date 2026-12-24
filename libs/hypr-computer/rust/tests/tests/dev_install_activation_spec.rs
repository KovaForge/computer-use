//! #35: installed, the daemon starts on the first agent connection and again
//! after a crash, from the socket the install's units describe. The test
//! plays systemd's part from those units (spec35/systemd.rs). Written from the
//! spec alone; spec35/ says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec35/mod.rs"]
mod spec35;

use spec35::World;
use spec35::systemd::{Systemd, wait_until_connected};
use support::Shim;

/// An agent starting the installed shim.
fn agent(world: &World) -> Shim {
    Shim::spawn(world.command(&world.installed("hypr-computer-shim")))
}

#[test]
fn the_first_agent_connection_starts_the_installed_daemon() {
    let world = World::new();
    world.install().assert_ok("the install");
    let systemd = Systemd::listen(&world);

    // The agent connects while no daemon runs, as after login.
    let mut shim = agent(&world);
    wait_until_connected(shim.pid());
    let _daemon = systemd.start_service();

    let init = shim.initialize();
    assert_eq!(init["serverInfo"]["name"], "hypr-computer");
    // The installed daemon found the installed screen next to it.
    assert_eq!(shim.screenshot().width, 1280);
}

#[test]
fn a_crashed_daemon_is_started_again_on_the_same_socket() {
    let world = World::new();
    world.install().assert_ok("the install");
    let systemd = Systemd::listen(&world);
    let mut first = systemd.start_service();
    let mut before = agent(&world);
    before.initialize();
    before.screenshot();

    first.kill_9();
    before.wait_exit();

    // As Restart= does: the same ExecStart=, on the socket systemd kept.
    let _again = systemd.start_service();
    let mut after = agent(&world);
    let init = after.initialize();
    assert_eq!(init["serverInfo"]["name"], "hypr-computer");
    assert_eq!(after.screenshot().width, 1280);
}
