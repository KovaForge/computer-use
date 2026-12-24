//! #35: the developer install puts the four prebuilt binaries in place
//! together, as built, or nothing at all. Written from the spec alone;
//! spec35/ says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec35/mod.rs"]
mod spec35;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use spec35::{BINARIES, World, artifact, tree};

#[test]
fn a_downloaded_artifact_is_installed_as_built_and_executable() {
    let world = World::new();
    // As downloaded from a workflow run: the execute bits are gone.
    let from = artifact(&world, "artifact", false);
    world.install_from(&from).assert_ok("the install");
    for bin in BINARIES {
        let installed = world.installed(bin);
        let bytes = fs::read(&installed)
            .unwrap_or_else(|e| panic!("{bin} isn't installed at {}: {e}", installed.display()));
        assert!(
            bytes == fs::read(from.join(bin)).unwrap(),
            "the installed {bin} differs from the one given"
        );
        let mode = fs::metadata(&installed).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o755, "{bin} is installed with mode {mode:o}");
    }
}

#[test]
fn an_incomplete_build_installs_nothing() {
    let world = World::new();
    let from = artifact(&world, "artifact", false);
    fs::remove_file(from.join("hypr-computer-screen")).unwrap();
    let before = tree::snapshot(&world.home());

    let ran = world.install_from(&from);
    assert!(
        !ran.success,
        "the install worked without hypr-computer-screen:\n{}",
        ran.stdout
    );
    assert!(
        ran.stderr.contains("hypr-computer-screen"),
        "the install failed without saying hypr-computer-screen is missing:\n{}",
        ran.stderr
    );
    let changes = tree::diff(&before, &tree::snapshot(&world.home()));
    assert!(
        changes.is_empty(),
        "a failed install changed the home:\n{changes}"
    );
    assert!(
        world.systemctl_calls().is_empty(),
        "a failed install asked systemd {:?}",
        world.systemctl_calls()
    );
}
