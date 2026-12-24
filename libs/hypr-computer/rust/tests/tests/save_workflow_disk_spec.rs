//! #194: a real daemon's session saves its steps with `save_workflow` into
//! the user's data dir (`$XDG_DATA_HOME`, else `~/.local/share`), private,
//! with what was typed and the secret nowhere on disk, in the journal or in
//! the action log, and lists the tool as one that isn't read-only. Written
//! from the spec alone; spec194/ says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec34/mod.rs"]
mod spec34;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use spec34::{Setup, World, assert_nowhere, loose_entries};
use spec194::WORKFLOW_FILE;

/// The workflow `w` under the store `dir` must be saved, private, holding
/// neither `typed` nor `secret`.
#[track_caller]
fn assert_saved_privately(world: &World, dir: &Path, typed: &str, secret: &str) {
    let doc = dir.join("w").join(WORKFLOW_FILE);
    let document: Value = serde_json::from_slice(&fs::read(&doc).unwrap()).unwrap();
    assert_eq!(document["version"], json!(1));
    assert_eq!(document["name"], json!("w"));
    assert_eq!(
        document["inputs"],
        json!([{"name": "text_1", "kind": "text"}, {"name": "secret_1", "kind": "secret"}])
    );
    let own = dir.parent().unwrap();
    assert_eq!(
        loose_entries(own),
        Vec::<String>::new(),
        "everything under {} is 0700 or 0600",
        own.display()
    );
    assert!(
        dir.join("w").join("step-1.png").is_file(),
        "the click's image"
    );
    for (needle, what) in [(typed, "text the agent typed"), (secret, "a secret")] {
        assert_nowhere(&world.everything(), needle, &world.daemon_output(), what);
    }
}

/// Session 1's task: a click, a text, Tab, a secret; then the save.
fn task(world: &mut World, typed: &str, secret: &str) -> String {
    let mut a = world.agent("alpha");
    a.probe.wait_keyboard_focus();
    let start = world.after_setup(1);
    a.shim.ok("click", json!({"x": 640, "y": 400}));
    a.shim.ok("type", json!({ "text": typed }));
    a.shim.ok("key", json!({"keys": "Tab"}));
    a.shim.ok("type", json!({ "text": secret }));
    let reply = a.shim.ok(
        "save_workflow",
        json!({"name": "w", "description": "Fills the form.", "secret": [secret]}),
    );
    let records = world.wait_records(1, start + 5);
    let save = records
        .iter()
        .rev()
        .find(|r| r.tool() == "save_workflow")
        .expect("the save is logged");
    assert_eq!(save.result(), "ok");
    assert_eq!(
        save.arguments()["secret"],
        json!([{"characters": secret.chars().count()}]),
        "the log keeps the secret's length only"
    );
    reply.text()
}

#[test]
fn a_session_saves_into_the_home_data_dir() {
    let (typed, secret) = ("hcDiskTypedR4n", "hcDiskSecretJ9w");
    let mut world = World::new();
    let text = task(&mut world, typed, secret);
    assert!(
        text.contains(
            "saved workflow \"w\": 4 steps (session steps 1 to 4)\n\
             inputs: text_1 (text), secret_1 (secret)"
        ),
        "{text}"
    );
    let dir = world.home().join(".local/share/hypr-computer/workflows");
    assert_saved_privately(&world, &dir, typed, secret);
}

#[test]
fn a_session_saves_into_xdg_data_home_when_it_is_set() {
    let (typed, secret) = ("hcXdgTypedB2v", "hcXdgSecretK7m");
    let data = tempfile::tempdir().unwrap();
    let mut world = World::with(Setup {
        daemon_env: vec![("XDG_DATA_HOME".to_owned(), OsString::from(data.path()))],
        ..Setup::default()
    });
    task(&mut world, typed, secret);
    let dir: PathBuf = data.path().join("hypr-computer/workflows");
    assert_saved_privately(&world, &dir, typed, secret);
    assert_nowhere(data.path(), typed, "", "text the agent typed");
    assert_nowhere(data.path(), secret, "", "a secret");
    assert!(
        !world.home().join(".local/share/hypr-computer").exists(),
        "nothing under the home's data dir"
    );
}

#[test]
fn tools_list_gives_save_workflow_as_not_read_only() {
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
    assert_eq!(tool["annotations"]["readOnlyHint"], json!(false), "{tool}");
    let mut required: Vec<&str> = tool["inputSchema"]["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    required.sort_unstable();
    assert_eq!(required, ["description", "name"]);
}
