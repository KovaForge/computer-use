//! #193: recording a session's steps writes nothing to disk. A real session
//! types text no log keeps, clicks, scrolls, drags and runs a batch; nothing
//! new appears on disk but the action log, and the text is in no file, while
//! the session runs or after it ends. Written from the spec alone; spec193/
//! says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../spec34/mod.rs"]
mod spec34;

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::json;
use spec34::{World, assert_nowhere, files_under};

/// Every file in the test's dirs that isn't the action log's or the daemon's
/// output.
fn files_besides_the_log(world: &World) -> BTreeSet<PathBuf> {
    let log = world.log_dir();
    files_under(&world.everything())
        .into_iter()
        .filter(|f| !f.starts_with(&log))
        .filter(|f| {
            f.parent() != Some(world.everything().as_path())
                || !f
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("daemon-"))
        })
        .collect()
}

/// A path under the test's dirs that names a workflow.
fn workflow_paths(world: &World) -> Vec<PathBuf> {
    let mut found = Vec::new();
    spec34::walk(&world.everything(), &mut |p, _| {
        if p.file_name()
            .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("workflow"))
        {
            found.push(p.to_path_buf());
        }
    });
    found
}

#[test]
fn recording_a_session_writes_nothing_to_disk() {
    let typed = "hcRecordK7vQ2mZ";
    let in_batch = "hcRecordB4xN8wT";

    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let start = world.after_setup(1);
    let before = files_besides_the_log(&world);

    a.shim.ok("click", json!({"x": 640, "y": 400}));
    a.shim.ok("type", json!({"text": typed}));
    a.shim
        .ok("scroll", json!({"x": 300, "y": 300, "amount": 2}));
    a.shim
        .ok("drag", json!({"x1": 100, "y1": 100, "x2": 200, "y2": 200}));
    a.shim.ok(
        "batch",
        json!({"screenshot": false, "steps": [
            {"action": "click", "x": 5, "y": 795},
            {"action": "type", "text": in_batch},
            {"action": "key", "keys": "Return"},
        ]}),
    );
    // The click, type, scroll and drag, the batch's three steps and the batch.
    world.wait_records(1, start + 8);

    let new: Vec<_> = files_besides_the_log(&world)
        .difference(&before)
        .cloned()
        .collect();
    assert!(
        new.is_empty(),
        "files written besides the action log: {new:?}"
    );
    assert!(
        workflow_paths(&world).is_empty(),
        "{:?}",
        workflow_paths(&world)
    );
    for text in [typed, in_batch] {
        assert_nowhere(
            &world.everything(),
            text,
            &world.daemon_output(),
            "text the agent typed",
        );
    }

    // The session ends, and the daemon with it, as systemd stops it.
    drop(a);
    world.restart_daemon();
    assert!(
        workflow_paths(&world).is_empty(),
        "{:?}",
        workflow_paths(&world)
    );
    for text in [typed, in_batch] {
        assert_nowhere(
            &world.everything(),
            text,
            &world.daemon_output(),
            "text the agent typed, once the session has ended",
        );
    }
}
