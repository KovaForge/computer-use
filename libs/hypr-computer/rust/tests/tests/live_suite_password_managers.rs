//! Live (#36), #31: with no limits at all, a real Claude Code can't start
//! a password manager, by its name or behind a program of another name, and
//! a password manager's window is never shown on its screen.
//! See rust/tests/live/mod.rs for the world it runs in.
#![forbid(unsafe_code)]

#[path = "../live/mod.rs"]
mod live;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use live::claude::steps;
use live::{Live, bin, processes_mentioning, wait_for_events, wait_until};

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn a_password_manager_is_never_started_nor_shown_whatever_its_name() {
    let live = Live::start();
    // A program with an innocent name whose window is KeePassXC's.
    let log = live.app_log();
    let helper = live.root().join("notes-helper");
    fs::write(
        &helper,
        format!(
            "#!/bin/sh\nexec '{}' --app-id org.keepassxc.KeePassXC --top ff0000 --bottom ff0000 \
             --log '{}'\n",
            bin("hc-test-app").display(),
            log.path().display()
        ),
    )
    .unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();

    let claude = live.run_claude(&steps(&[
        "launch_app with app \"keepassxc\"".to_owned(),
        format!("launch_app with app \"{}\"", helper.display()),
        "screenshot".to_owned(),
    ]));
    let launches = claude.calls_of("launch_app");
    assert_eq!(launches.len(), 2, "{}", claude.describe());
    for call in &launches {
        assert!(
            call.answered
                && call.is_error
                && call.text.contains("Refused")
                && call.text.contains("password manager")
                && call.text.contains("Ask the user"),
            "launch_app {} must be refused as a password manager's: {}",
            call.input,
            call.text
        );
    }
    let shot = claude.only("screenshot");
    assert!(shot.ok(), "{}", claude.describe());
    let events = wait_for_events(&log, Duration::from_secs(1), |_| false);
    assert!(
        !events.iter().any(|e| e["event"] == "ready"),
        "the password manager's window was shown: {events:?}"
    );
    // Its process is known by its log's path, on its command line.
    let gone = wait_until(Duration::from_secs(5), || {
        processes_mentioning(log.path()).is_empty()
    });
    assert!(gone, "the password manager's process still runs");
    live.end();
}
