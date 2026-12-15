//! #178 (178-1): `click`, `move`, `type`, `key`, `scroll` and `drag` take an
//! optional boolean `screenshot` (default false); true adds an image block,
//! the screen after the action, to the result. A failed or refused action
//! gets no screenshot. Written from the spec alone; spec178/ says what
//! interface it assumes. (`open_url`'s are in screenshot_option_open_url_spec.)
#![forbid(unsafe_code)]

#[path = "../spec138/mod.rs"]
mod spec138;
#[path = "../spec178/mod.rs"]
mod spec178;

use serde_json::{Value, json};
use spec138::probe::Event;
use spec138::result::{batch, images, is_error, is_tool_error, names_step, text};
use spec138::spec34::spec28::{Agent, Image};
use spec138::{World, assert_stopped};
use spec178::SHOT_TOOLS;

/// The tools that take `screenshot` and need no browser: a call of each.
fn calls() -> Vec<(&'static str, Value)> {
    vec![
        ("click", json!({"x": 321, "y": 123})),
        ("move", json!({"x": 400, "y": 250})),
        ("type", json!({"text": "hi"})),
        ("key", json!({"keys": "Return"})),
        ("scroll", json!({"x": 640, "y": 400, "amount": 2})),
        ("drag", json!({"x1": 100, "y1": 100, "x2": 300, "y2": 300})),
    ]
}

fn with_shot(mut args: Value, shot: Value) -> Value {
    args["screenshot"] = shot;
    args
}

fn call(a: &mut Agent, tool: &str, args: Value) -> Value {
    a.shim.call(tool, args).raw
}

/// The kinds of the result's content blocks, in order.
fn kinds(raw: &Value) -> Vec<String> {
    raw["result"]["content"]
        .as_array()
        .map(|c| {
            c.iter()
                .map(|b| b["type"].as_str().unwrap_or("?").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Every text block, in order.
fn text_blocks(raw: &Value) -> Vec<String> {
    raw["result"]["content"]
        .as_array()
        .map(|c| {
            c.iter()
                .filter_map(|b| b["text"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The text blocks with the first one's step number (` (step N)`, which
/// every recorded action that worked ends with) taken off, and that number.
fn unnumbered(raw: &Value) -> (Vec<String>, Option<u64>) {
    let mut blocks = text_blocks(raw);
    let mut number = None;
    if let Some(first) = blocks.first_mut()
        && let Some(rest) = first.strip_suffix(')')
        && let Some(at) = rest.rfind(" (step ")
        && let Ok(n) = rest[at + " (step ".len()..].parse()
    {
        number = Some(n);
        first.truncate(at);
    }
    (blocks, number)
}

fn tools(a: &mut Agent) -> Vec<Value> {
    let list = a.shim.request("tools/list", json!({}));
    list["result"]["tools"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("tools/list failed: {list}"))
}

fn tool_named(tools: &[Value], name: &str) -> Value {
    tools
        .iter()
        .find(|t| t["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("no tool {name}"))
}

#[test]
fn the_schemas_have_a_boolean_screenshot_defaulting_to_false_but_open_url_and_batchs() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let tools = tools(&mut a);
    for name in SHOT_TOOLS {
        let schema = &tool_named(&tools, name)["inputSchema"];
        let prop = &schema["properties"]["screenshot"];
        assert_eq!(prop["type"], "boolean", "{name}: {schema}");
        // 178-4: `open_url` shows the screen by default; the rest don't.
        let default = json!(name == "open_url");
        assert_eq!(prop["default"], default, "{name}: {schema}");
        assert!(
            prop["description"]
                .as_str()
                .is_some_and(|d| !d.trim().is_empty()),
            "{name}: `screenshot` needs a description: {schema}"
        );
        assert!(
            !schema["required"]
                .as_array()
                .is_some_and(|r| r.contains(&json!("screenshot"))),
            "{name}: `screenshot` is optional: {schema}"
        );
    }
    for name in ["screenshot", "launch_app"] {
        let schema = &tool_named(&tools, name)["inputSchema"];
        assert!(
            schema["properties"].get("screenshot").is_none(),
            "{name} doesn't take `screenshot`: {schema}"
        );
    }
    let batch = &tool_named(&tools, "batch")["inputSchema"];
    assert_eq!(batch["properties"]["screenshot"]["type"], "boolean");
    let mut actions: Vec<&str> =
        batch["properties"]["steps"]["items"]["properties"]["action"]["enum"]
            .as_array()
            .map(|e| e.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
    actions.sort_unstable();
    assert_eq!(
        actions,
        [
            "click",
            "drag",
            "key",
            "move",
            "press_control",
            "scroll",
            "type"
        ],
        "a batch's steps are the input tools: {batch}"
    );
}

#[test]
fn true_adds_one_png_of_the_screen_after_the_action() {
    for (tool, args) in calls() {
        let mut world = World::new();
        let mut a = world.agent("alpha");
        a.probe.wait_keyboard_focus();
        let before = a.shim.screenshot();
        let plain = call(&mut a, tool, args.clone());
        assert!(!is_error(&plain), "{tool}: {plain}");
        assert_eq!(images(&plain), 0, "{tool}: no image by default: {plain}");

        let raw = call(&mut a, tool, with_shot(args.clone(), json!(true)));
        assert!(!is_error(&raw), "{tool}: {raw}");
        assert_eq!(images(&raw), 1, "{tool}: exactly one image: {raw}");
        let kinds = kinds(&raw);
        assert_eq!(kinds.first().map(String::as_str), Some("text"), "{tool}");
        assert_eq!(kinds.last().map(String::as_str), Some("image"), "{tool}");
        let (text, number) = unnumbered(&raw);
        let (plain_text, plain_number) = unnumbered(&plain);
        assert_eq!(
            text, plain_text,
            "{tool}: the text is what the action says alone"
        );
        assert_eq!(
            (plain_number, number),
            (Some(1), Some(2)),
            "{tool}: each call says its own step number"
        );
        let block = raw["result"]["content"]
            .as_array()
            .and_then(|c| c.iter().find(|b| b["type"] == "image"))
            .cloned()
            .unwrap_or_default();
        assert_eq!(block["mimeType"], "image/png", "{tool}: {block}");
        let shot = Image::from_result(&raw["result"]);
        assert_eq!((shot.width, shot.height), (1280, 800), "{tool}");
        // It is the screen after the action: the same as a screenshot taken
        // right after, and not the one from before it.
        assert!(
            a.shim.screenshot() == shot,
            "{tool}: the image must be of the screen after the action"
        );
        if tool == "click" || tool == "type" || tool == "key" {
            assert!(
                shot != before,
                "{tool}: the probe repaints on input, so the image must differ from before"
            );
        }
    }
}

#[test]
fn false_null_or_absent_gives_the_result_as_before() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let args = json!({"x": 50, "y": 60});
    let base = call(&mut a, "click", args.clone());
    let (base_text, base_number) = unnumbered(&base);
    assert_eq!(base_number, Some(1), "{base}");
    for (shot, step) in [(json!(false), 2), (Value::Null, 3)] {
        let raw = call(&mut a, "click", with_shot(args.clone(), shot.clone()));
        assert!(!is_error(&raw), "screenshot {shot}: {raw}");
        assert_eq!(images(&raw), 0, "screenshot {shot}: {raw}");
        assert_eq!(
            unnumbered(&raw),
            (base_text.clone(), Some(step)),
            "screenshot {shot}"
        );
        assert_eq!(kinds(&raw), kinds(&base), "screenshot {shot}");
    }
}

#[test]
fn a_failed_action_gives_its_error_alone() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let start = world.after_setup(1);
    // Off the 1280x800 screen: only running the call finds it.
    let off = call(
        &mut a,
        "click",
        json!({"x": 1280, "y": 5, "screenshot": true}),
    );
    assert!(is_tool_error(&off), "{off}");
    assert_eq!(images(&off), 0, "no screenshot after a failure: {off}");
    // Bad arguments: missing `y`.
    let bad = call(&mut a, "click", json!({"x": 5, "screenshot": true}));
    assert!(is_error(&bad), "{bad}");
    assert_eq!(images(&bad), 0, "{bad}");
    // A beyond-the-screen scroll point.
    let scroll = call(
        &mut a,
        "scroll",
        json!({"x": 640, "y": 900, "amount": 1, "screenshot": true}),
    );
    assert!(is_error(&scroll), "{scroll}");
    assert_eq!(images(&scroll), 0, "{scroll}");

    world.wait_records(1, start + 3);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let tools_called: Vec<String> = world.session_records(1)[start..]
        .iter()
        .map(|r| r.tool().to_owned())
        .collect();
    assert_eq!(
        tools_called,
        ["click", "click", "scroll"],
        "no screenshot is taken after a failed action: {tools_called:?}"
    );
}

#[test]
fn a_refused_call_gets_no_screenshot() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let start = world.after_setup(1);

    world.user_runs(&["allow", "--read-only"]);
    for (tool, args) in calls() {
        let raw = call(&mut a, tool, with_shot(args, json!(true)));
        let said = text(&raw).to_lowercase();
        assert!(
            is_tool_error(&raw) && said.contains("read-only") && said.contains("ask the user"),
            "{tool}: read-only refuses it: {raw}"
        );
        assert_eq!(images(&raw), 0, "{tool}: a refusal has no image: {raw}");
    }
    world.user_runs(&["allow", "--off"]);

    world.user_runs(&["stop"]);
    for (tool, args) in calls() {
        let reply = a.shim.call(tool, with_shot(args, json!(true)));
        assert_stopped(&reply, tool);
        assert_eq!(images(&reply.raw), 0, "{tool}: {}", reply.raw);
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        world.session_records(1)[start..]
            .iter()
            .all(|r| r.tool() != "screenshot"),
        "a refused call takes no screenshot: {:?}",
        world.session_records(1)[start..]
            .iter()
            .map(|r| (r.tool().to_owned(), r.result().to_owned()))
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_screenshot_that_is_not_a_boolean_is_bad_arguments() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let mark = a.probe.mark();
    for (tool, args) in calls() {
        for bad in [json!("yes"), json!(1), json!([true]), json!({})] {
            let raw = call(&mut a, tool, with_shot(args.clone(), bad.clone()));
            assert!(is_error(&raw), "{tool} screenshot {bad}: {raw}");
            assert!(
                text(&raw).contains("screenshot"),
                "{tool}: the message must name `screenshot`: {raw}"
            );
            assert_eq!(images(&raw), 0, "{tool}: {raw}");
        }
    }
    let events = a.probe.settle(mark);
    assert!(
        !events.iter().any(|e| matches!(
            e,
            Event::Button { .. } | Event::Key { .. } | Event::Wheel { .. } | Event::Axis { .. }
        )),
        "bad arguments reach nothing: {events:?}"
    );
}

#[test]
fn a_batch_step_does_not_take_screenshot() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let mark = a.probe.mark();
    let raw = call(
        &mut a,
        "batch",
        batch(json!([
            {"action": "move", "x": 10, "y": 10},
            {"action": "click", "x": 20, "y": 20, "screenshot": true},
        ])),
    );
    assert!(is_error(&raw), "{raw}");
    let said = text(&raw);
    assert!(names_step(&said, 2), "names step 2: {raw}");
    assert!(said.contains("screenshot"), "names `screenshot`: {raw}");
    assert_eq!(images(&raw), 0, "{raw}");
    let events = a.probe.settle(mark);
    assert!(
        !events.iter().any(|e| matches!(e, Event::Motion { .. })),
        "a bad batch runs nothing: {events:?}"
    );
    // The batch's own `screenshot` still works.
    let ok = call(
        &mut a,
        "batch",
        json!({"steps": [{"action": "move", "x": 10, "y": 10}], "screenshot": true}),
    );
    assert!(!is_error(&ok), "{ok}");
    assert_eq!(images(&ok), 1, "{ok}");
}

#[test]
fn the_screenshot_is_logged_as_a_screenshot_call_after_the_action() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let start = world.after_setup(1);
    let raw = call(
        &mut a,
        "click",
        json!({"x": 40, "y": 50, "screenshot": true}),
    );
    assert!(!is_error(&raw), "{raw}");
    let plain = call(&mut a, "click", json!({"x": 40, "y": 50}));
    assert!(!is_error(&plain), "{plain}");
    world.wait_records(1, start + 3);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let records = world.session_records(1);
    let got: Vec<(&str, &str)> = records[start..]
        .iter()
        .map(|r| (r.tool(), r.result()))
        .collect();
    assert_eq!(
        got,
        [("click", "ok"), ("screenshot", "ok"), ("click", "ok")],
        "the action's record, then the screenshot's; none for the call without it"
    );
}
