//! #212: the daemon builds the tool list once and keeps it; what an agent
//! receives from `tools/list` must not change. Through the real daemon.
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec195/mod.rs"]
mod spec195;
#[path = "../support/mod.rs"]
mod support;

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

use serde_json::{Value, json};
use spec194::{WORKFLOW_FILE, workflows_dir};
use spec195::document;
use support::{Daemon, Env, Shim, agent, hypr_computer};

/// The whole `tools/list` answer of this session.
fn list(shim: &mut Shim) -> Value {
    let list = shim.request("tools/list", json!({}));
    assert!(list.get("error").is_none(), "tools/list failed: {list}");
    list["result"].clone()
}

fn started(env: &Env) -> Shim {
    let mut shim = Shim::start(env);
    shim.initialize();
    shim
}

/// Saves workflow `name` where the daemon of `env` keeps them.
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

fn run_workflow(result: &Value) -> Value {
    result["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tools: {result}"))
        .iter()
        .find(|t| t["name"] == "run_workflow")
        .unwrap_or_else(|| panic!("run_workflow is listed: {result}"))
        .clone()
}

fn description(result: &Value) -> String {
    run_workflow(result)["description"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The answer without `run_workflow`, the one tool that depends on the
/// session.
fn without_run_workflow(result: &Value) -> Vec<Value> {
    let mut tools = result["tools"].as_array().unwrap().clone();
    tools.retain(|t| t["name"] != "run_workflow");
    tools
}

#[test]
fn many_tools_lists_in_one_session_give_the_same_answer() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = started(&env);
    let first = list(&mut shim);
    assert!(first["tools"].as_array().unwrap().len() > 5, "{first}");
    for i in 0..200 {
        assert_eq!(list(&mut shim), first, "tools/list number {i} differs");
    }
}

#[test]
fn two_sessions_get_the_same_answer() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut one = started(&env);
    let mut two = started(&env);
    let first = list(&mut one);
    assert_eq!(list(&mut two), first);
    assert_eq!(list(&mut one), first);
}

#[test]
fn a_saved_workflow_is_listed_by_the_very_next_tools_list_in_every_session() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut one = started(&env);
    let mut other = started(&env);
    let before = list(&mut one);
    assert_eq!(list(&mut other), before);

    save(&env, "sign-in");

    let after = list(&mut one);
    assert_ne!(description(&after), description(&before));
    assert!(description(&after).contains("sign-in"), "{after}");
    assert_eq!(list(&mut other), after, "another session sees it too");
    let late = started(&env).request("tools/list", json!({}))["result"].clone();
    assert_eq!(late, after, "a session that starts later sees it too");
    assert_eq!(
        without_run_workflow(&after),
        without_run_workflow(&before),
        "every other tool is untouched"
    );
}

#[test]
fn a_forgotten_workflow_is_gone_from_the_very_next_tools_list_in_every_session() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut one = started(&env);
    let mut other = agent(&env);
    let before = list(&mut one);
    save(&env, "sign-in");
    let saved = list(&mut one);
    assert!(description(&saved).contains("sign-in"), "{saved}");

    let reply = other.call("forget_workflow", json!({"name": "sign-in"}));
    assert_ne!(reply["isError"], json!(true), "{reply}");

    assert_eq!(list(&mut other), before, "the forgetting session");
    assert_eq!(list(&mut one), before, "the other session");
}

#[test]
fn run_workflow_follows_every_save_and_forget_and_returns_to_the_start() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = agent(&env);
    let start = list(&mut shim);
    for round in 0..3 {
        save(&env, "a");
        let one = description(&list(&mut shim));
        save(&env, "b");
        let two = description(&list(&mut shim));
        assert_ne!(one, two, "round {round}");
        shim.call("forget_workflow", json!({"name": "a"}));
        shim.call("forget_workflow", json!({"name": "b"}));
        assert_eq!(list(&mut shim), start, "round {round}");
    }
}

#[test]
fn a_read_only_session_gets_the_same_tools_marked_the_same_way() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut before = started(&env);
    let normal = list(&mut before);

    let ran = hypr_computer(&env, &["allow", "--read-only"]);
    assert!(ran.success, "allow failed: {}", ran.stderr);

    // The session that was already running, and one that starts now.
    let mut after = started(&env);
    for answer in [list(&mut before), list(&mut after)] {
        assert_eq!(answer, normal);
    }
    let tools = normal["tools"].as_array().unwrap();
    let hint = |name: &str| {
        tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("no tool {name}"))["annotations"]["readOnlyHint"]
            .clone()
    };
    assert_eq!(hint("screenshot"), json!(true));
    assert_eq!(hint("click"), json!(false));
    assert_eq!(hint("run_workflow"), json!(false));
}

#[test]
fn every_tool_in_the_list_has_a_description_and_an_object_schema() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = started(&env);
    list(&mut shim);
    let answer = list(&mut shim);
    for tool in answer["tools"].as_array().unwrap() {
        assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
    }
}

#[test]
fn the_tools_keep_their_names_and_order() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = started(&env);
    assert_eq!(
        shim.tool_names(),
        [
            "screenshot",
            "launch_app",
            "click",
            "move",
            "type",
            "key",
            "scroll",
            "drag",
            "mouse_down",
            "mouse_up",
            "open_url",
            "save_workflow",
            "run_workflow",
            "forget_workflow",
            "controls",
            "read_screen",
            "press_control",
            "release_screen",
            "downloads",
            "wait_for",
            "request_takeover",
            "read_clipboard",
            "tabs",
            "tab",
            "windows",
            "focus_window",
            "desktop_screenshot",
            "desktop_windows",
            "batch"
        ]
    );
}

#[test]
fn a_session_that_disconnects_with_requests_queued_leaves_the_others_working() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut other = agent(&env);
    let expected = list(&mut other);

    let mut leaving = started(&env);
    for id in 1..=1000 {
        leaving
            .send(&json!({"jsonrpc": "2.0", "id": id + 100, "method": "tools/list", "params": {}}));
    }
    leaving.kill();

    assert_eq!(list(&mut other), expected, "the session still open");
    other.screenshot();
    let mut later = agent(&env);
    assert_eq!(list(&mut later), expected, "a session opened afterwards");
}
