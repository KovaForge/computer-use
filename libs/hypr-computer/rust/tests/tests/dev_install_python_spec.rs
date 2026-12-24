//! #35: installing the Rust version for development changes nothing for the
//! Python version: its files, its command, its registration with every
//! agent, its runtime files. Written from the spec alone; spec35/ says what
//! interface it assumes.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec35/mod.rs"]
mod spec35;

use std::path::{Path, PathBuf};

use spec35::{World, python, tree};

#[test]
fn installing_changes_nothing_of_the_python_install() {
    let world = World::new();
    python::install(&world);
    let home_before = tree::snapshot(&world.home());
    let run_before = tree::snapshot(&world.env.runtime_dir());

    world.install().assert_ok("the install");
    assert!(world.installed("hypr-computer-daemon").is_file());

    let home = tree::diff(&home_before, &tree::snapshot(&world.home()));
    let touched = home.touched();
    assert!(
        touched.is_empty(),
        "the install changed or removed what was there:\n{home}"
    );
    let lib = PathBuf::from(".local/lib/hypr-computer");
    let units = [
        PathBuf::from(".config/systemd/user/hypr-computer.socket"),
        PathBuf::from(".config/systemd/user/hypr-computer.service"),
    ];
    let ours = |p: &Path| p.starts_with(&lib) || units.iter().any(|u| u == p);
    // A new dir is fine only on the way to something of ours.
    let leads_to_ours = |p: &Path| lib.starts_with(p) || units.iter().any(|u| u.starts_with(p));
    let stray: Vec<&PathBuf> = home
        .added
        .iter()
        .filter(|p| !ours(p) && !leads_to_ours(p))
        .collect();
    assert!(
        stray.is_empty(),
        "the install added files outside ~/.local/lib/hypr-computer and its two units: {stray:?}"
    );

    let run = tree::diff(&run_before, &tree::snapshot(&world.env.runtime_dir()));
    assert!(
        run.is_empty(),
        "the install changed the runtime dir, where v0.8 keeps its stop and limits:\n{run}"
    );
    let ran = world.forbidden_calls();
    assert!(
        ran.is_empty(),
        "the install ran programs it must leave alone (agents' CLIs, uv, sudo, gh, hyprctl): {ran:?}"
    );
}
