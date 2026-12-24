//! #40: `hypr-computer version` prints the build's version, the workspace's,
//! with no daemon. Interface: tests/install/README.md, "Layer 2".
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

use std::time::Duration;

use spec40::{Lab, workspace_version};

#[test]
fn version_prints_the_workspace_version_without_a_daemon() {
    let lab = Lab::new();
    let mut cmd = lab.command(&support::bin("hypr-computer"));
    cmd.arg("version");
    let ran = lab.run(cmd, Duration::from_secs(10));
    ran.assert_ok("hypr-computer version");
    assert_eq!(
        ran.stdout.trim(),
        workspace_version(),
        "it must print [workspace.package] version of rust/Cargo.toml, alone\n{}",
        ran.said()
    );
    assert_eq!(ran.stdout.lines().count(), 1, "{}", ran.said());
}
