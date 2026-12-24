//! #138: `batch` runs several input actions in one call, in order, stops at
//! the first that fails and says which, and checks every step as a call of
//! its own: bad steps before anything runs, then the user's stop and limits
//! step by step. Written from the spec alone; spec138/ says what interface
//! it assumes.
#![forbid(unsafe_code)]

#[path = "../spec138/mod.rs"]
mod spec138;

use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use spec138::probe::{BTN_LEFT, Event, all_keys_released, typed};
use spec138::result::{
    batch, images, is_error, is_tool_error, mentions, names_step, step_line, step_lines,
    step_numbers, text,
};
use spec138::spec34::spec28::{Agent, Image, held_motions, is_input};
use spec138::{ACTIONS, MAX_STEPS, World, assert_stopped};

/// The first event from `start` on that `pred` picks, and its index.
fn find_from(events: &[Event], start: usize, pred: impl Fn(&Event) -> bool) -> Option<usize> {
    events
        .iter()
        .enumerate()
        .skip(start)
        .find(|(_, e)| pred(e))
        .map(|(i, _)| i)
}

/// Whether `e` is a left-button press at (`x`, `y`).
fn press_at(e: &Event, x: f64, y: f64) -> bool {
    matches!(e, Event::Button { button: BTN_LEFT, pressed: true, x: px, y: py, .. }
        if px.floor() == x && py.floor() == y)
}

/// Whether `e` is the pointer arriving at (`x`, `y`).
fn motion_to(e: &Event, x: f64, y: f64) -> bool {
    matches!(e, Event::Motion { x: px, y: py } if px.floor() == x && py.floor() == y)
}

/// Whether `e` is a press of the key named `name`.
fn key_down(e: &Event, name: &str) -> bool {
    matches!(e, Event::Key { name: n, pressed: true, .. } if n == name)
}

/// The left-button presses in `events`.
fn left_presses(events: &[Event]) -> Vec<(f64, f64)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Button {
                button: BTN_LEFT,
                pressed: true,
                x,
                y,
                ..
            } => Some((x.floor(), y.floor())),
            _ => None,
        })
        .collect()
}

/// Calls `batch` with `arguments`.
fn call_batch(a: &mut Agent, arguments: Value) -> Value {
    a.shim.call("batch", arguments).raw
}

#[test]
fn batch_is_listed_last_and_not_as_read_only() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let list = a.shim.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().cloned();
    let tools = tools.unwrap_or_else(|| panic!("tools/list failed: {list}"));
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        names.last(),
        Some(&"batch"),
        "tools/list must list batch after every other tool: {names:?}"
    );
    let tool = tools.last().unwrap();
    assert_eq!(
        tool["annotations"]["readOnlyHint"],
        json!(false),
        "batch gives input: tools/list must say readOnlyHint: false; it says {tool}"
    );
    let schema = &tool["inputSchema"];
    assert_eq!(schema["properties"]["steps"]["type"], "array", "{schema}");
    assert!(
        schema["required"]
            .as_array()
            .is_some_and(|r| r.contains(&json!("steps"))),
        "`steps` must be required: {schema}"
    );
    let mut actions: Vec<&str> =
        schema["properties"]["steps"]["items"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap_or_else(|| panic!("each step's `action` must have an enum: {schema}"))
            .iter()
            .filter_map(Value::as_str)
            .collect();
    actions.sort_unstable();
    let mut want = ACTIONS.to_vec();
    want.sort_unstable();
    assert_eq!(actions, want, "a step's actions are the input tools");
    assert!(
        !tool["description"].as_str().unwrap_or_default().is_empty(),
        "batch needs a description: {tool}"
    );
}

#[test]
fn every_kind_of_step_runs_in_order_and_says_what_it_did() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let mark = a.probe.mark();

    let raw = call_batch(
        &mut a,
        batch(json!([
            {"action": "click", "x": 200, "y": 300},
            {"action": "move", "x": 900, "y": 600},
            {"action": "type", "text": "hi"},
            {"action": "key", "keys": "Return"},
            {"action": "scroll", "x": 640, "y": 400, "amount": 2},
            {"action": "drag", "x1": 100, "y1": 100, "x2": 300, "y2": 300},
        ])),
    );
    assert!(!is_error(&raw), "the batch must work: {raw}");
    let lines = step_lines(&raw);
    let got: Vec<(usize, &str)> = lines.iter().map(|l| (l.n, l.action.as_str())).collect();
    assert_eq!(
        got,
        [
            (1, "click"),
            (2, "move"),
            (3, "type"),
            (4, "key"),
            (5, "scroll"),
            (6, "drag")
        ],
        "one line `Step N (ACTION): ...` per step, in order: {raw}"
    );
    assert!(
        lines[0].text.contains("Clicked at (200, 300)"),
        "a step's line says what the tool alone would: {:?}",
        lines[0]
    );
    assert!(
        lines[2].text.contains("Typed 2 characters"),
        "{:?}",
        lines[2]
    );
    assert_eq!(
        images(&raw),
        0,
        "no screenshot when `screenshot` is false: {raw}"
    );

    let ok = a.probe.wait_for(mark, |e| {
        left_presses(e).len() >= 2 && !held_motions(e).1 && e.iter().any(|e| key_down(e, "Return"))
    });
    let events = a.probe.settle(mark);
    assert!(ok, "not every step reached the app: {events:?}");
    let click = find_from(&events, 0, |e| press_at(e, 200.0, 300.0));
    let moved = click.and_then(|i| find_from(&events, i, |e| motion_to(e, 900.0, 600.0)));
    let typed_h = moved.and_then(|i| find_from(&events, i, |e| key_down(e, "h")));
    let ret = typed_h.and_then(|i| find_from(&events, i, |e| key_down(e, "Return")));
    let wheel = ret.and_then(|i| {
        find_from(&events, i, |e| {
            matches!(e, Event::Wheel { .. } | Event::Axis { .. })
        })
    });
    let drag = wheel.and_then(|i| find_from(&events, i, |e| press_at(e, 100.0, 100.0)));
    assert!(
        drag.is_some(),
        "the steps must reach the app in order: click, move, type, key, scroll, drag \
         (found up to: click {click:?}, move {moved:?}, type {typed_h:?}, key {ret:?}, \
         scroll {wheel:?}, drag {drag:?}); events: {events:?}"
    );
    assert_eq!(typed(&events), "hi\n");
    assert_eq!(
        left_presses(&events),
        [(200.0, 300.0), (100.0, 100.0)],
        "each click once"
    );
    assert!(
        all_keys_released(&events),
        "a key was left down: {events:?}"
    );
}

#[test]
fn screenshot_true_ends_with_the_screen_after_the_last_step() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let before = a.shim.screenshot();
    let mut args = batch(json!([
        {"action": "click", "x": 640, "y": 400},
        {"action": "move", "x": 300, "y": 200},
    ]));
    args["screenshot"] = json!(true);
    let raw = call_batch(&mut a, args);
    assert!(!is_error(&raw), "the batch must work: {raw}");
    assert_eq!(images(&raw), 1, "one screenshot, at the end: {raw}");
    assert_eq!(step_numbers(&raw), [1, 2], "{raw}");
    let shot = Image::from_result(&raw["result"]);
    assert_eq!((shot.width, shot.height), (1280, 800));
    assert!(
        shot != before,
        "the screenshot must show the screen after the steps (the probe repaints on input)"
    );
    // Nothing happened since: a fresh screenshot shows the same.
    assert!(
        a.shim.screenshot() == shot,
        "the batch's screenshot must be of the screen after its last step"
    );
}

#[test]
fn the_first_failing_step_stops_the_rest_and_is_named() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let mark = a.probe.mark();

    // x 1280 is off the 1280-pixel-wide screen: only running the step finds it.
    let raw = call_batch(
        &mut a,
        batch(json!([
            {"action": "click", "x": 100, "y": 100},
            {"action": "click", "x": 1280, "y": 5},
            {"action": "type", "text": "never"},
            {"action": "click", "x": 700, "y": 700},
        ])),
    );
    assert!(
        is_tool_error(&raw),
        "a batch whose step failed is a failed tool call, not a protocol error (step 1 did \
         happen): {raw}"
    );
    assert_eq!(
        step_numbers(&raw),
        [1, 2],
        "a line for each step that ran, the failing one last: {raw}"
    );
    assert_eq!(step_line(&raw, 2).action, "click");
    assert!(
        names_step(&text(&raw), 2),
        "the reply must name step 2: {raw}"
    );
    assert!(
        step_line(&raw, 1).text.contains("Clicked at (100, 100)"),
        "{raw}"
    );
    assert_eq!(images(&raw), 0, "no screenshot after a failure: {raw}");

    a.probe
        .wait_for(mark, |e| !left_presses(e).is_empty() && !held_motions(e).1);
    thread::sleep(Duration::from_millis(700));
    let events = a.probe.since(mark);
    assert_eq!(
        left_presses(&events),
        [(100.0, 100.0)],
        "step 1 ran, and nothing after step 2: {events:?}"
    );
    assert_eq!(typed(&events), "", "step 3 ran after step 2 failed");

    // A failure at the first step: nothing else runs.
    let mark = a.probe.mark();
    let raw = call_batch(
        &mut a,
        batch(json!([
            {"action": "scroll", "x": 640, "y": 900},
            {"action": "key", "keys": "a"},
        ])),
    );
    assert!(is_tool_error(&raw), "{raw}");
    assert_eq!(step_numbers(&raw), [1], "{raw}");
    assert!(
        names_step(&text(&raw), 1),
        "the reply must name step 1: {raw}"
    );
    let events = a.probe.settle(mark);
    assert!(
        !events.iter().any(|e| matches!(e, Event::Key { .. })),
        "step 2 ran after step 1 failed: {events:?}"
    );

    // The session goes on.
    let raw = call_batch(&mut a, batch(json!([{"action": "move", "x": 5, "y": 5}])));
    assert!(!is_error(&raw), "{raw}");
}

/// A bad batch: its arguments, the step it must name (if one), and words
/// of which its error must mention one.
struct Bad {
    args: Value,
    step: Option<usize>,
    words: &'static [&'static str],
}

fn bad(args: Value, step: Option<usize>, words: &'static [&'static str]) -> Bad {
    Bad { args, step, words }
}

fn moves(n: usize) -> Value {
    Value::Array(
        (0..n)
            .map(|i| json!({"action": "move", "x": 10 + (i % 60) * 20, "y": 400}))
            .collect(),
    )
}

#[test]
fn a_bad_step_is_an_error_naming_it_before_any_step_runs() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let ok_click = json!({"action": "click", "x": 640, "y": 400});
    let ok_key = json!({"action": "key", "keys": "a"});
    let ok_type = json!({"action": "type", "text": "ok"});
    let cases = [
        bad(
            batch(json!([ok_click, {"action": "hover", "x": 1, "y": 1}])),
            Some(2),
            &["hover", "action"],
        ),
        bad(
            batch(json!([ok_click, ok_key, {"action": "click", "x": 5}])),
            Some(3),
            &["y"],
        ),
        bad(
            batch(json!([{"action": "click", "x": "ten", "y": 5}])),
            Some(1),
            &["x", "ten"],
        ),
        bad(
            batch(json!([ok_type, {"action": "click", "x": 5, "y": 5, "count": 4}])),
            Some(2),
            &["count"],
        ),
        bad(
            batch(json!([ok_key, {"action": "click", "x": 5, "y": 5, "button": "side"}])),
            Some(2),
            &["button", "side"],
        ),
        bad(
            batch(json!([
                ok_click,
                {"action": "scroll", "x": 5, "y": 5, "direction": "sideways"}
            ])),
            Some(2),
            &["direction", "sideways"],
        ),
        bad(
            batch(json!([ok_type, {"action": "type", "text": "a\u{7}b"}])),
            Some(2),
            &["text"],
        ),
        bad(
            batch(json!([ok_click, {"action": "key"}])),
            Some(2),
            &["keys"],
        ),
        bad(
            batch(json!([ok_click, {"action": "drag", "x1": 1, "y1": 1, "x2": 2}])),
            Some(2),
            &["y2"],
        ),
        bad(
            batch(json!([ok_click, {"action": "screenshot"}])),
            Some(2),
            &["screenshot", "action"],
        ),
        bad(
            batch(json!([{"action": "launch_app", "app": "foot"}])),
            Some(1),
            &["launch_app", "action"],
        ),
        bad(
            batch(json!([ok_click, ok_key, {"action": "open_url", "url": "http://127.0.0.1:9/"}])),
            Some(3),
            &["open_url", "action"],
        ),
        bad(
            batch(json!([{"action": "batch", "steps": [ok_click]}])),
            Some(1),
            &["batch", "action"],
        ),
        bad(
            batch(json!([ok_click, {"x": 1, "y": 2}])),
            Some(2),
            &["action"],
        ),
        bad(batch(json!([ok_click, "click"])), Some(2), &[]),
        bad(json!({}), None, &["steps"]),
        bad(json!({"steps": "click"}), None, &["steps"]),
        bad(batch(json!([])), None, &["steps"]),
        bad(batch(moves(MAX_STEPS + 1)), None, &["50"]),
        bad(
            json!({"steps": [ok_click], "screenshot": "yes"}),
            None,
            &["screenshot"],
        ),
    ];
    let mut wrong = Vec::new();
    for case in &cases {
        let mark = a.probe.mark();
        let raw = call_batch(&mut a, case.args.clone());
        let said = text(&raw);
        if !is_error(&raw) {
            wrong.push(format!("{}: no error: {raw}", case.args));
        }
        if let Some(n) = case.step
            && !names_step(&said, n)
        {
            wrong.push(format!(
                "{}: the error doesn't name step {n}: {said:?}",
                case.args
            ));
        }
        if !case.words.is_empty() && !case.words.iter().any(|w| mentions(&said, w)) {
            wrong.push(format!(
                "{}: the error names none of {:?}: {said:?}",
                case.args, case.words
            ));
        }
        let got: Vec<Event> = a.probe.settle(mark).into_iter().filter(is_input).collect();
        if !got.is_empty() {
            wrong.push(format!(
                "{}: a step ran although the batch was bad: {got:?}",
                case.args
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} bad batches:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
    // The session goes on.
    let raw = call_batch(&mut a, batch(json!([ok_click])));
    assert!(!is_error(&raw), "{raw}");
}

#[test]
fn fifty_steps_run_and_fifty_one_are_refused() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let mark = a.probe.mark();
    let raw = call_batch(&mut a, batch(moves(MAX_STEPS)));
    assert!(
        !is_error(&raw),
        "{MAX_STEPS} steps is the most, not too many: {raw}"
    );
    assert_eq!(
        step_numbers(&raw),
        (1..=MAX_STEPS).collect::<Vec<_>>(),
        "a line per step: {raw}"
    );
    let last = (10 + ((MAX_STEPS - 1) % 60) * 20) as f64;
    assert!(
        a.probe
            .wait_for(mark, |e| e.iter().any(|e| motion_to(e, last, 400.0))),
        "the last move never reached the app: {:?}",
        a.probe.since(mark)
    );

    let mark = a.probe.mark();
    let raw = call_batch(&mut a, batch(moves(MAX_STEPS + 1)));
    assert!(
        is_error(&raw),
        "{} steps are too many: {raw}",
        MAX_STEPS + 1
    );
    let got: Vec<Event> = a.probe.settle(mark).into_iter().filter(is_input).collect();
    assert!(got.is_empty(), "a step of a too-long batch ran: {got:?}");
}

#[test]
fn read_only_refuses_the_whole_batch() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    world.user_runs(&["allow", "--read-only"]);

    let mark = a.probe.mark();
    let raw = call_batch(
        &mut a,
        batch(json!([
            {"action": "click", "x": 640, "y": 400},
            {"action": "type", "text": "x"},
        ])),
    );
    let said = text(&raw).to_lowercase();
    assert!(
        is_tool_error(&raw) && said.contains("read-only") && said.contains("ask the user"),
        "in read-only mode a batch is refused, saying read-only and to ask the user: {raw}"
    );
    let got: Vec<Event> = a.probe.settle(mark).into_iter().filter(is_input).collect();
    assert!(got.is_empty(), "a refused batch reached the app: {got:?}");
    a.shim.screenshot();

    world.user_runs(&["allow", "--off"]);
    let mark = a.probe.mark();
    let raw = call_batch(
        &mut a,
        batch(json!([{"action": "click", "x": 640, "y": 400}])),
    );
    assert!(!is_error(&raw), "with the limit off the batch runs: {raw}");
    assert!(
        a.probe.wait_for(mark, |e| !left_presses(e).is_empty()),
        "the click never landed"
    );
}

/// How much a slow app is typed in one step: long enough that the user's
/// command lands while it is still being typed.
const LONG: usize = 1500;

#[test]
fn a_limit_set_during_a_batch_stops_it_at_the_next_step() {
    let mut world = World::new();
    let mut a = world.slow_agent("alpha");
    a.probe.wait_keyboard_focus();
    let long = "x".repeat(LONG);

    let mark = a.probe.mark();
    let id = a.shim.begin(
        "batch",
        batch(json!([
            {"action": "type", "text": long},
            {"action": "click", "x": 640, "y": 400},
            {"action": "type", "text": "y"},
        ])),
    );
    let started = a.probe.wait_for(mark, |e| !typed(e).is_empty());
    assert!(
        started,
        "step 1 never started typing: {:?}",
        a.probe.since(mark)
    );

    world.user_runs(&["allow", "--read-only"]);

    let raw = a.shim.finish(id, Duration::from_secs(120)).raw;
    assert!(
        is_tool_error(&raw),
        "read-only set during step 1 must refuse step 2: {raw}"
    );
    assert_eq!(step_numbers(&raw), [1, 2], "{raw}");
    assert!(
        step_line(&raw, 1)
            .text
            .contains(&format!("Typed {LONG} characters")),
        "the step in progress finishes: {raw}"
    );
    let refusal = step_line(&raw, 2).text.to_lowercase();
    assert!(
        refusal.contains("read-only") && refusal.contains("ask the user"),
        "step 2's line must be the read-only refusal: {raw}"
    );
    assert!(names_step(&text(&raw), 2), "{raw}");

    let events = a.probe.settle(mark);
    assert_eq!(typed(&events), long, "all of step 1, and nothing of step 3");
    assert!(
        left_presses(&events).is_empty(),
        "step 2 was refused, yet its click landed: {events:?}"
    );
    world.user_runs(&["allow", "--off"]);
}

#[test]
fn a_stop_during_a_batch_ends_it_with_nothing_held_and_runs_no_more_steps() {
    let mut world = World::new();
    let mut a = world.slow_agent("alpha");
    a.probe.wait_keyboard_focus();
    let (x1, x2, y) = (100, 1100, 400);

    let mark = a.probe.mark();
    let id = a.shim.begin(
        "batch",
        batch(json!([
            {"action": "drag", "x1": x1, "y1": y, "x2": x2, "y2": y},
            {"action": "click", "x": 640, "y": 700},
            {"action": "type", "text": "z"},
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
    assert_eq!(
        step_numbers(&reply.raw),
        [1],
        "the stopped step is the last line: {}",
        reply.raw
    );
    assert!(
        step_line(&reply.raw, 1)
            .text
            .contains("Stopped by the user"),
        "{}",
        reply.raw
    );
    let released = a.probe.wait_for(mark, |e| !held_motions(e).1);
    thread::sleep(Duration::from_secs(1));
    let events = a.probe.since(mark);
    assert!(released, "the button was left held: {events:?}");
    assert_eq!(
        left_presses(&events),
        [(f64::from(x1), f64::from(y))],
        "only the drag's press: no step after it ran: {events:?}"
    );
    assert_eq!(typed(&events), "", "step 3 ran after the stop");
    assert!(
        all_keys_released(&events),
        "a key was left down: {events:?}"
    );

    // Stopped, a batch is refused whole; resumed, it runs.
    let mark = a.probe.mark();
    let reply = a.shim.call(
        "batch",
        batch(json!([{"action": "click", "x": 640, "y": 400}])),
    );
    assert_stopped(&reply, "a stopped agent's batch");
    let got: Vec<Event> = a.probe.settle(mark).into_iter().filter(is_input).collect();
    assert!(
        got.is_empty(),
        "a stopped agent's batch reached the app: {got:?}"
    );

    world.user_runs(&["resume"]);
    let mark = a.probe.mark();
    let reply = a.shim.call(
        "batch",
        batch(json!([{"action": "click", "x": 640, "y": 400}])),
    );
    assert!(!reply.is_error(), "after resume: {}", reply.raw);
    assert!(
        a.probe.wait_for(mark, |e| !left_presses(e).is_empty()),
        "after resume the batch's click never landed"
    );
}
