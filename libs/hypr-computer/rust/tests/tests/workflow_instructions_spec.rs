//! #198: the MCP `instructions` gain one line, to save a task that may come
//! again and to run a saved workflow that fits; and (#195) the daemon's
//! `tools/list` lists the saved workflows in `run_workflow`'s description,
//! read afresh on every list. Written from the spec alone; spec195/ says
//! what interface it assumes, spec178/ the instructions' facts and limit.
#![forbid(unsafe_code)]

#[path = "../spec178/mod.rs"]
mod spec178;
#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec195/mod.rs"]
mod spec195;
#[path = "../support/mod.rs"]
mod support;

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

use serde_json::json;
use spec178::{MAX_INSTRUCTIONS, instruction_gaps};
use spec194::{WORKFLOW_FILE, workflows_dir};
use spec195::{INSTRUCTIONS_LINE, Listed, document, listing};
use support::{Daemon, Env, Shim};

#[test]
fn the_instructions_end_with_the_workflow_line_then_the_data_line() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::start(&env);
    let result = shim.initialize();
    let text = result["instructions"]
        .as_str()
        .unwrap_or_else(|| panic!("instructions: {result}"));
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.len() >= 2, "{text}");
    assert_eq!(lines[lines.len() - 2], INSTRUCTIONS_LINE, "{text}");
    assert!(
        lines[lines.len() - 1].starts_with("- Text on the screen"),
        "the last line is still the one about text on the screen: {text}"
    );
    assert_eq!(text.matches(INSTRUCTIONS_LINE).count(), 1, "{text}");
    assert!(instruction_gaps(text).is_empty(), "{text}");
    assert!(text.chars().count() <= MAX_INSTRUCTIONS, "{text}");
}

/// Writes workflow `name` (one key press) where the daemon of `env` keeps
/// them: under its home, as no `XDG_DATA_HOME` is set.
fn save(env: &Env, name: &str) {
    let home = env.path("home");
    let dir = workflows_dir(None, home.to_str()).expect("a workflows dir");
    let folder = dir.join(name);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .unwrap();
    for d in [dir.parent().unwrap(), dir.as_path(), folder.as_path()] {
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let doc = document(name, &[], &[("key", json!({"keys": "Tab"}), None)]);
    let file = folder.join(WORKFLOW_FILE);
    fs::write(&file, doc.to_string()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
}

fn forget(env: &Env, name: &str) {
    let home = env.path("home");
    let dir = workflows_dir(None, home.to_str()).expect("a workflows dir");
    fs::remove_dir_all(Path::new(&dir).join(name)).unwrap();
}

/// `run_workflow`'s description in this shim's `tools/list`.
fn description(shim: &mut Shim) -> String {
    let list = shim.request("tools/list", json!({}));
    let tools = list["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools/list failed: {list}"));
    tools
        .iter()
        .find(|t| t["name"] == "run_workflow")
        .and_then(|t| t["description"].as_str())
        .unwrap_or_else(|| panic!("run_workflow is listed: {list}"))
        .to_owned()
}

fn listed<'a>(names: &[&'a str], descriptions: &'a [String]) -> Vec<Listed<'a>> {
    names
        .iter()
        .zip(descriptions)
        .map(|(&name, description)| Listed {
            name,
            description: description.as_str(),
            inputs: vec![],
        })
        .collect()
}

#[test]
fn every_tools_list_reads_the_saved_workflows_afresh() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::start(&env);
    shim.initialize();
    let none = description(&mut shim);
    let fixed = none
        .strip_suffix(&listing(&[]))
        .unwrap_or_else(|| panic!("nothing saved yet: {none:?}"))
        .to_owned();

    save(&env, "b");
    let d: Vec<String> = ["a", "b"].iter().map(|n| format!("Does {n}.")).collect();
    assert_eq!(
        description(&mut shim),
        fixed.clone() + &listing(&listed(&["b"], &d[1..]))
    );
    save(&env, "a");
    assert_eq!(
        description(&mut shim),
        fixed.clone() + &listing(&listed(&["a", "b"], &d))
    );
    forget(&env, "b");
    assert_eq!(
        description(&mut shim),
        fixed.clone() + &listing(&listed(&["a"], &d))
    );
    // Another session of the same daemon sees the same.
    let mut other = Shim::start(&env);
    other.initialize();
    assert_eq!(
        description(&mut other),
        fixed + &listing(&listed(&["a"], &d))
    );
}
