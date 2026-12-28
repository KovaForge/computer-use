//! #178 (178-4): `open_url` and `batch` show the screen by default, as
//! v0.8's did: their `screenshot` argument defaults to true, so a call that
//! works ends with an image unless `screenshot: false` says otherwise. The
//! other input tools keep their default (false). Written from the spec
//! alone; spec178/ says what interface it assumes. The tests that need a
//! browser are in screenshot_default_open_url_spec.
#![forbid(unsafe_code)]

#[path = "../spec138/mod.rs"]
mod spec138;
#[path = "../spec178/mod.rs"]
mod spec178;

use serde_json::{Value, json};
use spec138::result::{images, is_error, is_tool_error, step_numbers};
use spec138::spec34::spec28::Image;
use spec138::{World, assert_stopped, short, step_records};
use spec178::SHOT_TOOLS;

fn tools(world: &mut World) -> Vec<Value> {
    let mut a = world.agent("alpha");
    let list = a.shim.request("tools/list", json!({}));
    list["result"]["tools"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("tools/list failed: {list}"))
}

fn property(tools: &[Value], tool: &str) -> Value {
    tools
        .iter()
        .find(|t| t["name"] == tool)
        .map(|t| t["inputSchema"]["properties"]["screenshot"].clone())
        .unwrap_or_else(|| panic!("no tool {tool}"))
}

/// A batch of two moves, as the agent writes it: nothing about `screenshot`.
fn moves() -> Value {
    json!({"steps": [
        {"action": "move", "x": 300, "y": 200},
        {"action": "move", "x": 310, "y": 210},
    ]})
}

fn with(mut args: Value, shot: Value) -> Value {
    args["screenshot"] = shot;
    args
}

#[test]
fn the_schemas_say_open_url_and_batch_default_to_true_and_the_rest_to_false() {
    let mut world = World::new();
    let tools = tools(&mut world);
    for name in ["open_url", "batch", "request_takeover"] {
        let prop = property(&tools, name);
        assert_eq!(prop["type"], "boolean", "{name}: {prop}");
        assert_eq!(prop["default"], json!(true), "{name}: {prop}");
        let said = prop["description"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase();
        assert!(
            said.contains("default") && said.contains("false"),
            "{name}: the description says it is on by default and how to turn it off: {prop}"
        );
    }
    for name in SHOT_TOOLS.iter().filter(|n| **n != "open_url") {
        let prop = property(&tools, name);
        assert_eq!(prop["type"], "boolean", "{name}: {prop}");
        assert_eq!(prop["default"], json!(false), "{name}: {prop}");
    }
    let batch = tools.iter().find(|t| t["name"] == "batch").cloned();
    let step = batch.map(|b| b["inputSchema"]["properties"]["steps"]["items"].clone());
    assert!(
        step.is_some_and(|s| s["properties"].get("screenshot").is_none()),
        "a step still doesn't take `screenshot`"
    );
}

#[test]
fn a_batch_without_screenshot_ends_with_the_screen_after_its_last_step() {
    for absent in [None, Some(Value::Null)] {
        let mut world = World::new();
        let mut a = world.agent("alpha");
        a.probe.wait_keyboard_focus();
        let args = match absent {
            None => moves(),
            Some(null) => with(moves(), null),
        };
        let raw = a.shim.call("batch", args).raw;
        assert!(!is_error(&raw), "{raw}");
        assert_eq!(images(&raw), 1, "an image by default: {raw}");
        assert_eq!(step_numbers(&raw), [1, 2], "{raw}");
        let blocks = raw["result"]["content"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            blocks.last().map(|b| b["type"].clone()),
            Some(json!("image")),
            "the image comes last: {raw}"
        );
        let shot = Image::from_result(&raw["result"]);
        assert_eq!((shot.width, shot.height), (1280, 800));
        assert!(
            a.shim.screenshot() == shot,
            "the image is the screen after the last step"
        );
    }
}

#[test]
fn a_batch_with_screenshot_false_has_no_image_and_true_has_one() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let off = a.shim.call("batch", with(moves(), json!(false))).raw;
    assert!(!is_error(&off), "{off}");
    assert_eq!(images(&off), 0, "{off}");
    let on = a.shim.call("batch", with(moves(), json!(true))).raw;
    assert!(!is_error(&on), "{on}");
    assert_eq!(images(&on), 1, "{on}");
}

#[test]
fn a_failed_or_refused_batch_has_no_image_even_by_default() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let start = world.after_setup(1);
    // A point off the 1280-pixel-wide screen: only running the step finds it.
    let failed = a
        .shim
        .call(
            "batch",
            json!({"steps": [
                {"action": "click", "x": 100, "y": 100},
                {"action": "click", "x": 1280, "y": 5},
            ]}),
        )
        .raw;
    assert!(is_tool_error(&failed), "{failed}");
    assert_eq!(images(&failed), 0, "{failed}");
    // Bad steps.
    let bad = a
        .shim
        .call("batch", json!({"steps": [{"action": "click", "x": 1}]}))
        .raw;
    assert!(is_error(&bad), "{bad}");
    assert_eq!(images(&bad), 0, "{bad}");

    world.user_runs(&["allow", "--read-only"]);
    let refused = a.shim.call("batch", moves()).raw;
    assert!(is_tool_error(&refused), "{refused}");
    assert_eq!(images(&refused), 0, "{refused}");
    world.user_runs(&["allow", "--off"]);

    world.user_runs(&["stop"]);
    let stopped = a.shim.call("batch", moves());
    assert_stopped(&stopped, "a stopped agent's batch");
    assert_eq!(images(&stopped.raw), 0, "{}", stopped.raw);

    std::thread::sleep(std::time::Duration::from_millis(300));
    let tools: Vec<String> = world.session_records(1)[start..]
        .iter()
        .map(|r| r.tool().to_owned())
        .collect();
    assert!(
        !tools.iter().any(|t| t == "screenshot"),
        "no screenshot is taken after a failed or refused batch: {tools:?}"
    );
}

#[test]
fn the_default_screenshot_is_logged_as_a_call_of_its_own_and_not_as_an_argument() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let start = world.after_setup(1);
    let raw = a.shim.call("batch", moves()).raw;
    assert!(!is_error(&raw), "{raw}");
    world.wait_records(1, start + 4);
    std::thread::sleep(std::time::Duration::from_millis(300));

    let steps: Vec<(String, Value, String)> = short(&step_records(&world, 1, start));
    let seen: Vec<(&str, &str)> = steps
        .iter()
        .map(|(t, _, r)| (t.as_str(), r.as_str()))
        .collect();
    assert_eq!(
        seen,
        [("move", "ok"), ("move", "ok"), ("screenshot", "ok")],
        "the steps' records, then the screenshot's: {steps:?}"
    );
    let batches: Vec<Value> = world.session_records(1)[start..]
        .iter()
        .filter(|r| r.tool() == "batch")
        .map(|r| r.arguments().clone())
        .collect();
    assert_eq!(batches.len(), 1, "{batches:?}");
    assert!(
        batches[0].get("screenshot").is_none(),
        "the log keeps what the agent sent, and it sent no `screenshot`: {}",
        batches[0]
    );
}

#[test]
fn the_other_input_tools_still_give_no_image_by_default() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    for (tool, args) in [
        ("click", json!({"x": 20, "y": 30})),
        ("move", json!({"x": 40, "y": 50})),
        ("type", json!({"text": "a"})),
        ("key", json!({"keys": "Return"})),
        ("scroll", json!({"x": 640, "y": 400, "amount": 1})),
        ("drag", json!({"x1": 10, "y1": 10, "x2": 30, "y2": 30})),
    ] {
        let raw = a.shim.call(tool, args).raw;
        assert!(!is_error(&raw), "{tool}: {raw}");
        assert_eq!(images(&raw), 0, "{tool}: {raw}");
    }
}

#[test]
fn a_refused_open_url_logs_no_screenshot_even_by_default() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let start = world.after_setup(1);
    // Refused: the default adds no screenshot call after it.
    let refused = a
        .shim
        .call("open_url", json!({"url": "ftp://example.com/"}));
    assert!(refused.is_error(), "{}", refused.raw);
    world.wait_records(1, start + 1);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let tools: Vec<String> = world.session_records(1)[start..]
        .iter()
        .map(|r| r.tool().to_owned())
        .collect();
    assert_eq!(tools, ["open_url"], "{tools:?}");
}
