//! #178 (178-5): a `screenshot` that isn't a boolean is bad arguments, on
//! every tool that takes it, `open_url` and `batch` included: never read as
//! "no image" or as "image" by guessing (a diagnosis run saw
//! `"screenshot": "true"` silently give no image). Written from the spec
//! alone; spec178/ says what interface it assumes. The test that needs a
//! browser is in screenshot_strict_open_url_spec.
#![forbid(unsafe_code)]

#[path = "../spec138/mod.rs"]
mod spec138;
#[path = "../spec178/mod.rs"]
mod spec178;

use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use spec138::World;
use spec138::probe::Event;
use spec138::result::{images, is_error, text};
use spec178::SHOT_TOOLS;

/// What is neither true, false nor null.
fn not_booleans() -> Vec<Value> {
    vec![
        json!("true"),
        json!("false"),
        json!("True"),
        json!("yes"),
        json!("1"),
        json!(""),
        json!(0),
        json!(1),
        json!(2.5),
        json!([]),
        json!([true]),
        json!({}),
        json!({"value": true}),
    ]
}

/// A call of each tool that works without a browser, with a mark of what
/// reaching the screen would look like left to the test.
fn calls() -> Vec<(&'static str, Value)> {
    vec![
        ("click", json!({"x": 321, "y": 123})),
        ("move", json!({"x": 400, "y": 250})),
        ("type", json!({"text": "hi"})),
        ("key", json!({"keys": "Return"})),
        ("scroll", json!({"x": 640, "y": 400, "amount": 2})),
        ("drag", json!({"x1": 100, "y1": 100, "x2": 300, "y2": 300})),
        (
            "batch",
            json!({"steps": [
                {"action": "move", "x": 500, "y": 300},
                {"action": "click", "x": 510, "y": 310},
                {"action": "type", "text": "x"},
            ]}),
        ),
        // Bad before a browser is asked for; the next test looks at that.
        ("open_url", json!({"url": "http://127.0.0.1:9/"})),
    ]
}

fn with_shot(mut args: Value, shot: Value) -> Value {
    args["screenshot"] = shot;
    args
}

#[test]
fn every_tool_that_takes_screenshot_refuses_one_that_is_not_a_boolean() {
    // The seven of SHOT_TOOLS, and batch.
    let names: Vec<&str> = calls().iter().map(|(t, _)| *t).collect();
    for tool in SHOT_TOOLS.iter().chain(&["batch"]) {
        assert!(names.contains(tool), "the test must cover {tool}");
    }
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let mark = a.probe.mark();
    let mut wrong = Vec::new();
    for (tool, args) in calls() {
        for bad in not_booleans() {
            let raw = a.shim.call(tool, with_shot(args.clone(), bad.clone())).raw;
            if !is_error(&raw) {
                wrong.push(format!("{tool} screenshot {bad}: no error: {raw}"));
            } else if !text(&raw).contains("screenshot") {
                wrong.push(format!("{tool} screenshot {bad}: doesn't name it: {raw}"));
            }
            if images(&raw) != 0 {
                wrong.push(format!("{tool} screenshot {bad}: has an image: {raw}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    let events = a.probe.settle(mark);
    assert!(
        !events.iter().any(|e| matches!(
            e,
            Event::Button { .. }
                | Event::Key { .. }
                | Event::Wheel { .. }
                | Event::Axis { .. }
                | Event::Motion { .. }
        )),
        "bad arguments reach nothing, no step of a batch included: {events:?}"
    );
}

#[test]
fn the_string_true_is_not_silently_an_image_or_none() {
    // The diagnosis run's case, on the two tools whose default is now true
    // and on one whose default is false: an error each, never a plain result.
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    for (tool, args) in [
        ("click", json!({"x": 5, "y": 5})),
        (
            "batch",
            json!({"steps": [{"action": "move", "x": 5, "y": 5}]}),
        ),
        ("open_url", json!({"url": "http://127.0.0.1:9/"})),
    ] {
        let raw = a.shim.call(tool, with_shot(args, json!("true"))).raw;
        assert!(is_error(&raw), "{tool}: {raw}");
        assert!(text(&raw).contains("screenshot"), "{tool}: {raw}");
        assert_eq!(images(&raw), 0, "{tool}: {raw}");
    }
}

#[test]
fn a_bad_screenshot_is_one_invalid_record_and_no_screenshot_record() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let start = world.after_setup(1);
    let mut sent = 0;
    for (tool, args) in calls() {
        let raw = a.shim.call(tool, with_shot(args, json!("true"))).raw;
        assert!(is_error(&raw), "{tool}: {raw}");
        sent += 1;
    }
    world.wait_records(1, start + sent);
    thread::sleep(Duration::from_millis(300));
    let got: Vec<(String, String)> = world.session_records(1)[start..]
        .iter()
        .map(|r| (r.tool().to_owned(), r.result().to_owned()))
        .collect();
    let want: Vec<(String, String)> = calls()
        .iter()
        .map(|(t, _)| ((*t).to_owned(), "invalid".to_owned()))
        .collect();
    assert_eq!(
        got, want,
        "one `invalid` record per call: no step ran, no screenshot was taken"
    );
}

#[test]
fn true_false_and_null_are_still_fine() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let args = json!({"steps": [{"action": "move", "x": 5, "y": 5}]});
    for (shot, want) in [(json!(true), 1), (json!(false), 0), (Value::Null, 1)] {
        let raw = a
            .shim
            .call("batch", with_shot(args.clone(), shot.clone()))
            .raw;
        assert!(!is_error(&raw), "batch screenshot {shot}: {raw}");
        assert_eq!(images(&raw), want, "batch screenshot {shot}: {raw}");
    }
    for (shot, want) in [(json!(true), 1), (json!(false), 0), (Value::Null, 0)] {
        let raw = a
            .shim
            .call("click", json!({"x": 5, "y": 5, "screenshot": shot}))
            .raw;
        assert!(!is_error(&raw), "click screenshot {shot}: {raw}");
        assert_eq!(images(&raw), want, "click screenshot {shot}: {raw}");
    }
}
