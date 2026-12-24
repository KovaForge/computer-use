//! #178 (178-2): the tool descriptions steer agents to `batch` for forms and
//! several steps of input, and tell them about the `screenshot` option. Only
//! those facts are checked, not the wording. Written from the spec alone;
//! spec178/ says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../spec138/mod.rs"]
mod spec138;
#[path = "../spec178/mod.rs"]
mod spec178;

use serde_json::{Value, json};
use spec138::World;
use spec178::SHOT_TOOLS;

fn descriptions() -> Vec<(String, String)> {
    let mut world = World::new();
    let mut a = world.agent("alpha");
    let list = a.shim.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().cloned();
    tools
        .unwrap_or_else(|| panic!("tools/list failed: {list}"))
        .iter()
        .map(|t: &Value| {
            (
                t["name"].as_str().unwrap_or_default().to_owned(),
                t["description"].as_str().unwrap_or_default().to_lowercase(),
            )
        })
        .collect()
}

fn of<'a>(all: &'a [(String, String)], name: &str) -> &'a str {
    all.iter()
        .find(|(n, _)| n == name)
        .map(|(_, d)| d.as_str())
        .unwrap_or_else(|| panic!("no tool {name}"))
}

#[test]
fn batch_says_it_is_for_forms_and_several_steps_and_takes_screenshot() {
    let all = descriptions();
    let d = of(&all, "batch");
    for word in ["form", "step", "screenshot"] {
        assert!(
            d.contains(word),
            "batch's description must mention `{word}`: {d}"
        );
    }
}

#[test]
fn each_input_tool_mentions_its_screenshot_option() {
    let all = descriptions();
    for name in SHOT_TOOLS {
        let d = of(&all, name);
        assert!(
            d.contains("screenshot"),
            "{name}'s description must mention the `screenshot` option: {d}"
        );
    }
}

#[test]
fn the_tools_a_batch_can_run_point_to_batch_for_several_in_a_row() {
    let all = descriptions();
    for name in ["click", "move", "type", "key", "scroll", "drag"] {
        let d = of(&all, name);
        assert!(
            d.contains("batch"),
            "{name}'s description must point to `batch` for several actions in a row: {d}"
        );
    }
}
