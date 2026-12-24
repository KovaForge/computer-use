//! #35: running the developer install again is safe: with the same binaries
//! it changes nothing; with new ones it replaces them, even while the daemon
//! and a screen run them. Written from the spec alone; spec35/ says what
//! interface it assumes.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec35/mod.rs"]
mod spec35;

use std::fs;

use spec35::systemd::Systemd;
use spec35::{BINARIES, World, artifact, tree};
use support::Shim;

#[test]
fn installing_again_changes_nothing() {
    let world = World::new();
    world.install().assert_ok("the first install");
    let before = tree::snapshot(&world.home());
    world.install().assert_ok("the second install");
    let changes = tree::diff(&before, &tree::snapshot(&world.home()));
    assert!(
        changes.is_empty(),
        "installing the same binaries again changed:\n{changes}"
    );
}

#[test]
fn new_binaries_replace_the_running_ones() {
    let world = World::new();
    world.install().assert_ok("the first install");
    let systemd = Systemd::listen(&world);
    let _daemon = systemd.start_service();
    // An agent's session, so the installed screen runs too.
    let mut shim = Shim::spawn(world.command(&world.installed("hypr-computer-shim")));
    shim.initialize();
    shim.screenshot();

    let new = artifact(&world, "new", true);
    world
        .install_from(&new)
        .assert_ok("installing new binaries while the daemon runs");
    for bin in BINARIES {
        assert!(
            fs::read(world.installed(bin)).unwrap() == fs::read(new.join(bin)).unwrap(),
            "{bin} wasn't replaced by the new one"
        );
    }
}
