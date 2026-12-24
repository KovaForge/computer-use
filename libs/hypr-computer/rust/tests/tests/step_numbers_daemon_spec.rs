//! Step numbers, through a real daemon, shim and screen: each action that
//! worked ends its answer with ` (step N)`, a batch's lines each carry their
//! own, a screenshot or a failed call gets none, and `save_workflow` from the
//! number an answer gave saves exactly that step and the ones after it.
//! Written from the spec alone; spec34's helpers start the daemon.
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec34/mod.rs"]
mod spec34;

use std::fs;

use serde_json::{Value, json};
use spec34::World;
use spec34::spec28::Reply;
use spec194::WORKFLOW_FILE;

/// The first text of a reply: the action's own.
#[track_caller]
fn first_text(reply: &Reply) -> String {
    reply.raw["result"]["content"]
        .as_array()
        .and_then(|c| c.iter().find_map(|b| b["text"].as_str()))
        .unwrap_or_else(|| panic!("no text in {}", reply.raw))
        .to_owned()
}

/// The step number a text ends with, ` (step N)`; `None` if it has none.
fn step_number(text: &str) -> Option<u64> {
    let rest = text.strip_suffix(')')?;
    let at = rest.rfind(" (step ")?;
    rest[at + " (step ".len()..].parse().ok()
}

#[test]
fn a_real_session_numbers_its_steps_and_saves_from_one() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();

    let click = a.shim.ok("click", json!({"x": 470, "y": 120}));
    assert_eq!(first_text(&click), "Clicked at (470, 120). (step 1)");

    let shot = a.shim.ok("screenshot", json!({}));
    assert!(!shot.text().contains("(step "), "{}", shot.raw);

    // Off the screen: refused, so it uses no number up.
    let off = a.shim.call("click", json!({"x": 5000, "y": 5000}));
    assert!(off.is_error(), "{}", off.raw);
    assert!(!off.text().contains("(step "), "{}", off.raw);

    let b = a.shim.ok("type", json!({"text": "hcStepNumbers"}));
    assert_eq!(first_text(&b), "Typed 13 characters. (step 2)");

    let batch = a.shim.ok(
        "batch",
        json!({
            "steps": [
                {"action": "key", "keys": "Tab"},
                {"action": "type", "text": "Hello, world!"},
            ],
            "screenshot": false,
        }),
    );
    assert_eq!(
        first_text(&batch),
        "Step 1 (key): Pressed Tab. (step 3)\n\
         Step 2 (type): Typed 13 characters. (step 4)"
    );

    let c = a
        .shim
        .ok("key", json!({"keys": "Return", "screenshot": true}));
    assert_eq!(first_text(&c), "Pressed Return. (step 5)");

    let from = step_number(&first_text(&b)).expect("B's number");
    let saved = a.shim.ok(
        "save_workflow",
        json!({
            "name": "w",
            "description": "From B on.",
            "from_step": from,
            "fixed": ["hcStepNumbers", "Hello, world!"],
        }),
    );
    let text = saved.text();
    assert!(
        text.contains("saved workflow \"w\": 4 steps (session steps 2 to 5)"),
        "{text}"
    );
    assert!(
        !text.contains("(step "),
        "save_workflow's answer has no step number: {text}"
    );

    let doc = world
        .home()
        .join(".local/share/hypr-computer/workflows/w")
        .join(WORKFLOW_FILE);
    let document: Value = serde_json::from_slice(&fs::read(&doc).unwrap()).unwrap();
    let tools: Vec<&str> = document["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["tool"].as_str().unwrap())
        .collect();
    assert_eq!(tools, ["type", "key", "type", "key"], "B and what followed");
    assert_eq!(
        document["steps"][0]["arguments"],
        json!({"text": "hcStepNumbers"})
    );
}

#[test]
fn the_listed_from_step_says_the_number_is_in_each_answer() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let list = a.shim.request("tools/list", json!({}));
    let tool = list["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools/list failed: {list}"))
        .iter()
        .find(|t| t["name"] == json!("save_workflow"))
        .cloned()
        .unwrap_or_else(|| panic!("no save_workflow in {list}"));
    let from_step = tool["inputSchema"]["properties"]["from_step"]["description"]
        .as_str()
        .unwrap_or_else(|| panic!("from_step has no description: {tool}"))
        .to_lowercase();
    assert!(from_step.contains("answer"), "{from_step:?}");
}
