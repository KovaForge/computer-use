//! #138: a batch's steps each go in the action log (#34) as the same calls
//! made one by one would, typed text by its length only, and the batch call
//! itself gets one record. Written from the spec alone; spec138/ says what
//! interface it assumes.
#![forbid(unsafe_code)]

#[path = "../spec138/mod.rs"]
mod spec138;

use std::time::Duration;

use serde_json::{Value, json};
use spec138::probe::Event;
use spec138::result::{batch, is_error, is_tool_error};
use spec138::{World, assert_nowhere, assert_stopped, batch_records, short, step_records};

fn rec(tool: &str, arguments: Value, result: &str) -> (String, Value, String) {
    (tool.to_owned(), arguments, result.to_owned())
}

/// Waits until session `n` has `count` records from `start` on.
fn wait_for_records(world: &World, n: u64, start: usize, count: usize) {
    world.wait_records(n, start + count);
    // Anything extra would be written with the rest.
    std::thread::sleep(Duration::from_millis(300));
}

#[test]
fn each_step_is_logged_as_its_own_call_and_typed_text_by_its_length() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let start = world.after_setup(1);
    let secret = "hunter2 Secret!";

    let reply = a.shim.call(
        "batch",
        batch(json!([
            {"action": "click", "x": 640, "y": 400},
            {"action": "type", "text": secret},
            {"action": "key", "keys": "ctrl+l"},
            {"action": "key", "keys": "a"},
        ])),
    );
    assert!(!reply.is_error(), "{}", reply.raw);
    wait_for_records(&world, 1, start, 5);

    assert_eq!(
        short(&step_records(&world, 1, start)),
        [
            rec("click", json!({"x": 640, "y": 400}), "ok"),
            rec("type", json!({"text": {"characters": 15}}), "ok"),
            rec("key", json!({"keys": "ctrl+l"}), "ok"),
            rec("key", json!({"keys": {"characters": 1}}), "ok"),
        ],
        "one record per step, in order, each as that call alone would be recorded"
    );
    assert_eq!(
        short(&batch_records(&world, 1, start)),
        [rec(
            "batch",
            json!({"steps": [
                {"action": "click", "x": 640, "y": 400},
                {"action": "type", "text": {"characters": 15}},
                {"action": "key", "keys": "ctrl+l"},
                {"action": "key", "keys": {"characters": 1}},
            ], "screenshot": false}),
            "ok"
        )],
        "the batch call itself gets one record, its steps recorded as their tools record them"
    );
    assert_nowhere(
        &world.everything(),
        secret,
        &world.daemon_output(),
        "text typed in a batch",
    );
}

#[test]
fn the_final_screenshot_is_logged_after_the_steps() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let start = world.after_setup(1);

    let reply = a.shim.call(
        "batch",
        json!({"steps": [{"action": "move", "x": 100, "y": 200}], "screenshot": true}),
    );
    assert!(!reply.is_error(), "{}", reply.raw);
    wait_for_records(&world, 1, start, 3);

    assert_eq!(
        short(&step_records(&world, 1, start)),
        [
            rec("move", json!({"x": 100, "y": 200}), "ok"),
            rec("screenshot", json!({}), "ok"),
        ]
    );
    let batches = batch_records(&world, 1, start);
    assert_eq!(batches.len(), 1, "{batches:?}");
    assert_eq!(batches[0].result(), "ok");
    assert_eq!(batches[0].arguments()["screenshot"], json!(true));
}

#[test]
fn a_failed_step_is_logged_as_an_error_and_later_steps_not_at_all() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let start = world.after_setup(1);
    let never = "never typed 31337";

    let reply = a.shim.call(
        "batch",
        batch(json!([
            {"action": "click", "x": 100, "y": 100},
            {"action": "click", "x": 1280, "y": 5},
            {"action": "type", "text": never},
        ])),
    );
    assert!(is_tool_error(&reply.raw), "{}", reply.raw);
    wait_for_records(&world, 1, start, 3);

    assert_eq!(
        short(&step_records(&world, 1, start)),
        [
            rec("click", json!({"x": 100, "y": 100}), "ok"),
            rec("click", json!({"x": 1280, "y": 5}), "error"),
        ],
        "the steps that ran; none for the step that didn't"
    );
    let batches = batch_records(&world, 1, start);
    assert_eq!(batches.len(), 1, "{batches:?}");
    assert_eq!(batches[0].result(), "error");
    assert_nowhere(
        &world.everything(),
        never,
        &world.daemon_output(),
        "text of a step that never ran",
    );
}

#[test]
fn a_bad_batch_is_one_invalid_record_and_no_step_records() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let start = world.after_setup(1);
    let secret = "pw-in-a-bad-batch";

    let reply = a.shim.call(
        "batch",
        batch(json!([
            {"action": "type", "text": secret},
            {"action": "hover", "x": 1, "y": 1},
        ])),
    );
    assert!(is_error(&reply.raw), "{}", reply.raw);
    wait_for_records(&world, 1, start, 1);

    assert!(
        step_records(&world, 1, start).is_empty(),
        "no step of a bad batch runs, so none is logged: {:?}",
        step_records(&world, 1, start)
    );
    let batches = batch_records(&world, 1, start);
    assert_eq!(batches.len(), 1, "{batches:?}");
    assert_eq!(batches[0].result(), "invalid");
    assert_eq!(
        batches[0].arguments()["steps"][0],
        json!({"action": "type", "text": {"characters": 17}}),
        "a bad batch's valid steps are recorded as their tools record them: {:?}",
        batches[0]
    );
    assert_nowhere(
        &world.everything(),
        secret,
        &world.daemon_output(),
        "text typed in a bad batch",
    );
}

#[test]
fn a_batch_refused_in_read_only_mode_is_one_error_record() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let start = world.after_setup(1);
    world.user_runs(&["allow", "--read-only"]);

    let reply = a.shim.call(
        "batch",
        batch(json!([
            {"action": "click", "x": 100, "y": 100},
            {"action": "key", "keys": "Return"},
        ])),
    );
    assert!(is_tool_error(&reply.raw), "{}", reply.raw);
    wait_for_records(&world, 1, start, 1);

    assert!(
        step_records(&world, 1, start).is_empty(),
        "read-only refuses the batch as a whole, so no step runs or is logged: {:?}",
        step_records(&world, 1, start)
    );
    let batches = batch_records(&world, 1, start);
    assert_eq!(batches.len(), 1, "{batches:?}");
    assert_eq!(batches[0].result(), "error");
}

#[test]
fn a_step_the_user_stopped_is_logged_as_stopped() {
    let mut world = World::new();
    let mut a = world.slow_agent("alpha");
    let start = world.after_setup(1);

    let mark = a.probe.mark();
    let id = a.shim.begin(
        "batch",
        batch(json!([
            {"action": "drag", "x1": 100, "y1": 400, "x2": 1100, "y2": 400},
            {"action": "click", "x": 640, "y": 700},
        ])),
    );
    let pressed = a.probe.wait_for(mark, |e| {
        e.iter()
            .any(|e| matches!(e, Event::Button { pressed: true, .. }))
    });
    assert!(pressed, "the drag never pressed: {:?}", a.probe.since(mark));
    world.user_runs(&["stop"]);
    let reply = a.shim.finish(id, Duration::from_secs(30));
    assert_stopped(&reply, "a batch whose step the user stopped");
    wait_for_records(&world, 1, start, 2);

    assert_eq!(
        short(&step_records(&world, 1, start)),
        [rec(
            "drag",
            json!({"x1": 100, "y1": 400, "x2": 1100, "y2": 400}),
            "stopped"
        )],
        "the stopped step, and no record for the step after it"
    );
    let batches = batch_records(&world, 1, start);
    assert_eq!(batches.len(), 1, "{batches:?}");
    assert_eq!(batches[0].result(), "stopped");
    world.user_runs(&["resume"]);
}
