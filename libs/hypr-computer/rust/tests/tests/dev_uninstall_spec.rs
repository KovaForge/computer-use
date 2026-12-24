//! #35: `scripts/dev-install.sh --uninstall` stops the daemon and removes
//! what the developer install put in place, and nothing else: the Python
//! version is as it was. Written from the spec alone; spec35/ says what
//! interface it assumes.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec35/mod.rs"]
mod spec35;

use spec35::tree::{self, Entry};
use spec35::{World, python};

#[test]
fn uninstalling_leaves_the_home_as_it_was_before_the_install() {
    let world = World::new();
    python::install(&world);
    let home_before = tree::snapshot(&world.home());
    let run_before = tree::snapshot(&world.env.runtime_dir());
    world.install().assert_ok("the install");
    world.clear_systemctl_calls();

    world.uninstall().assert_ok("the uninstall");

    let after = tree::snapshot(&world.home());
    let home = tree::diff(&home_before, &after);
    assert!(
        home.touched().is_empty(),
        "the uninstall changed or removed what was there before the install:\n{home}"
    );
    // Empty dirs on the way may stay; nothing else of the install may.
    let left: Vec<_> = home
        .added
        .iter()
        .filter(|p| {
            !matches!(after[*p], Entry::Dir { .. }) || p.starts_with(".local/lib/hypr-computer")
        })
        .collect();
    assert!(left.is_empty(), "the uninstall left {left:?}");
    let run = tree::diff(&run_before, &tree::snapshot(&world.env.runtime_dir()));
    assert!(
        run.is_empty(),
        "the uninstall changed the runtime dir:\n{run}"
    );

    let calls = world.systemctl_calls();
    let shown = format!("{calls:?}");
    assert!(
        calls.iter().all(|c| c.iter().any(|a| a == "--user")),
        "systemctl not asked as the user (--user): {shown}"
    );
    let stops = |unit: &str| {
        calls.iter().any(|c| {
            let names = c.iter().any(|a| a == unit);
            let stop = c.iter().any(|a| a == "stop")
                || (c.iter().any(|a| a == "disable") && c.iter().any(|a| a == "--now"));
            names && stop
        })
    };
    let disables = calls
        .iter()
        .any(|c| c.iter().any(|a| a == "disable") && c.iter().any(|a| a == "hypr-computer.socket"));
    assert!(
        disables && stops("hypr-computer.socket"),
        "the uninstall must disable and stop hypr-computer.socket: {shown}"
    );
    assert!(
        stops("hypr-computer.service"),
        "the uninstall must stop hypr-computer.service, so no daemon runs the removed binaries: {shown}"
    );
    let ran = world.forbidden_calls();
    assert!(ran.is_empty(), "the uninstall ran {ran:?}");
}

#[test]
fn uninstalling_twice_or_before_any_install_works() {
    let world = World::new();
    world
        .uninstall()
        .assert_ok("uninstalling with nothing installed");
    world.install().assert_ok("the install");
    world.uninstall().assert_ok("the uninstall");
    world.uninstall().assert_ok("uninstalling again");
    assert!(!world.lib_dir().exists());
    assert!(!world.socket_unit().exists() && !world.service_unit().exists());
}
