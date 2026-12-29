//! Regression and contract tests for #254 (Agent Workspace 10 live-view slot
//! release and automatic idle handoff) and #259 (cold-start grace wait on the
//! first tool call right after MCP `initialize`).
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::hyprland::SHOW_VIEWS;
use support::{Daemon, Desktop, Env, Image, Shim, TIMEOUT, bin, daemon_bin, hypr_computer, text};

/// Starts agents `first..=last`, called `agent-<n>`, each with its screen ready.
fn agents(env: &Env, first: u64, last: u64) -> Vec<Shim> {
    (first..=last)
        .map(|n| {
            let mut shim = Shim::start(env);
            shim.initialize_as(&format!("agent-{n}"));
            shim.screenshot();
            shim
        })
        .collect()
}

/// Returns the current live-view titles on `desktop`.
fn view_titles(desktop: &mut Desktop) -> Vec<String> {
    desktop.views().into_iter().map(|v| v.title).collect()
}

/// Whether a raw JSON-RPC response from `tools/call` represents an error
/// (either a protocol error or a tool result with `isError: true`).
fn is_error_response(raw: &Value) -> bool {
    raw.get("error").is_some() || raw["result"]["isError"] == json!(true)
}

/// Extracts human-readable text from a raw JSON-RPC response.
fn response_text(raw: &Value) -> String {
    let mut out = String::new();
    if let Some(msg) = raw["error"]["message"].as_str() {
        out.push_str(msg);
    }
    if raw["result"].get("content").is_some() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&text(&raw["result"]));
    }
    out
}

/// Calls a tool and asserts it succeeded (neither a protocol error nor `isError: true`).
fn call_ok(shim: &mut Shim, name: &str, arguments: Value) -> Value {
    let result = shim.call(name, arguments);
    assert_ne!(
        result["isError"],
        json!(true),
        "{name} returned a tool error: {result}"
    );
    result
}

/// Polls `desktop.views()` until `pred` holds for the view titles, returning them.
fn wait_for_view_titles(
    desktop: &mut Desktop,
    mut pred: impl FnMut(&[String]) -> bool,
    desc: &str,
    daemon: &Daemon,
) -> Vec<String> {
    let end = Instant::now() + TIMEOUT;
    loop {
        let titles = view_titles(desktop);
        if pred(&titles) {
            return titles;
        }
        assert!(
            Instant::now() < end,
            "timed out waiting for {desc}; desktop views: {titles:?}\ndaemon log:\n{}",
            daemon.log()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// Starts a daemon whose screens are held back until the file `go` exists
/// (same mechanism as `spec25::Daemon::with_screen_held_back`).
fn daemon_with_screen_held_back(env: &Env, go: &Path) -> Daemon {
    let script = env.path("held-back-screen.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nfor i in $(seq 3000); do [ -e '{}' ] && exec '{}' \"$@\"; sleep 0.01; done; exit 1\n",
            go.display(),
            bin("hypr-computer-screen").display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let mut cmd = env.command(&daemon_bin());
    cmd.env("HYPR_COMPUTER_SCREEN", script);
    Daemon::spawn(env, cmd, "daemon.log")
}

#[test]
fn release_screen_is_listed_before_batch_as_read_only_and_works_under_read_only() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let _daemon = Daemon::start_on(&env, &desktop);
    let mut shim = Shim::start(&env);
    shim.initialize_as("agent-1");
    shim.screenshot();
    let views = desktop.wait_for_views(1);
    assert_eq!(views[0].title, "agent-1 (session 1)");

    let list = shim.request("tools/list", json!({}));
    let tools = list["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools/list failed: {list}"));
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        names.last(),
        Some(&"batch"),
        "batch must remain the last tool in tools/list: {names:?}"
    );
    let release_pos = names
        .iter()
        .position(|&name| name == "release_screen")
        .unwrap_or_else(|| panic!("tools/list must expose release_screen: {names:?}"));
    let batch_pos = names.len() - 1;
    assert!(
        release_pos < batch_pos,
        "release_screen must be listed before batch: {names:?}"
    );
    let tool = &tools[release_pos];
    assert_eq!(
        tool["annotations"]["readOnlyHint"],
        json!(true),
        "release_screen must declare readOnlyHint: true so it works under --read-only and --allow: {tool}"
    );
    assert!(
        !tool["description"].as_str().unwrap_or_default().is_empty(),
        "release_screen must have a description: {tool}"
    );

    // Enable read-only mode and verify release_screen still works and is idempotent.
    let allow = hypr_computer(&env, &["allow", "--read-only"]);
    assert!(
        allow.success,
        "`hypr-computer allow --read-only` failed: {}",
        allow.stderr
    );

    call_ok(&mut shim, "release_screen", json!({}));
    assert_eq!(desktop.wait_for_views(0), []);

    // Calling release_screen again when already released is a harmless idempotent success.
    call_ok(&mut shim, "release_screen", json!({}));
    thread::sleep(Duration::from_millis(150));
    assert_eq!(desktop.views(), []);
}

#[test]
fn release_screen_closes_view_promotes_fifth_agent_and_reacquires_silently_on_next_task() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let daemon = Daemon::start_on(&env, &desktop);

    let mut four = agents(&env, 1, 4);
    let initial: Vec<String> = desktop
        .wait_for_views(4)
        .into_iter()
        .map(|v| v.title)
        .collect();
    assert_eq!(
        initial,
        [1, 2, 3, 4].map(|n| format!("agent-{n} (session {n})"))
    );

    let mut fifth = agents(&env, 5, 5).remove(0);
    daemon.wait_for_log("session 5: no live view");
    assert_eq!(fifth.screenshot().width, 1280);
    assert!(
        !view_titles(&mut desktop).contains(&"agent-5 (session 5)".to_owned()),
        "agent-5 should be waiting while 4 slots are full"
    );

    // Agent 1 releases its slot without disconnecting; agent 5 is immediately promoted.
    call_ok(&mut four[0], "release_screen", json!({}));
    let after_promote = wait_for_view_titles(
        &mut desktop,
        |titles| {
            titles.len() == 4
                && titles.iter().any(|t| t == "agent-5 (session 5)")
                && !titles.iter().any(|t| t == "agent-1 (session 1)")
        },
        "agent-1 to close and agent-5 to be promoted",
        &daemon,
    );
    let expected_promoted: BTreeSet<String> = [2, 3, 4, 5]
        .into_iter()
        .map(|n| format!("agent-{n} (session {n})"))
        .collect();
    let got_promoted: BTreeSet<String> = after_promote.into_iter().collect();
    assert_eq!(got_promoted, expected_promoted);

    // Calling release_screen again on already-released agent 1 is harmless and idempotent
    // (also confirming agent 1's MCP session stayed connected).
    call_ok(&mut four[0], "release_screen", json!({}));

    // Free a slot by releasing agent 2's screen.
    call_ok(&mut four[1], "release_screen", json!({}));
    let after_free = wait_for_view_titles(
        &mut desktop,
        |titles| titles.len() == 3 && !titles.iter().any(|t| t == "agent-2 (session 2)"),
        "agent-2 to release its view",
        &daemon,
    );
    let expected_three: BTreeSet<String> = [3, 4, 5]
        .into_iter()
        .map(|n| format!("agent-{n} (session {n})"))
        .collect();
    let got_three: BTreeSet<String> = after_free.into_iter().collect();
    assert_eq!(got_three, expected_three);

    // Agent 1 gets a new task: it must automatically re-acquire a live view slot silently.
    let shot = four[0].screenshot();
    assert_eq!((shot.width, shot.height), (1280, 800));
    let after_reacquire = wait_for_view_titles(
        &mut desktop,
        |titles| titles.len() == 4 && titles.iter().any(|t| t == "agent-1 (session 1)"),
        "agent-1 to re-acquire a live view on its next tool call",
        &daemon,
    );
    let expected_reacquired: BTreeSet<String> = [1, 3, 4, 5]
        .into_iter()
        .map(|n| format!("agent-{n} (session {n})"))
        .collect();
    let got_reacquired: BTreeSet<String> = after_reacquire.into_iter().collect();
    assert_eq!(got_reacquired, expected_reacquired);

    let requests = desktop.hyprland.view_requests();
    assert!(
        !requests.contains(&SHOW_VIEWS.to_owned()),
        "slot promotion and re-acquisition must stay silent on workspace 10: {requests:?}"
    );
}

#[test]
fn idle_agent_automatically_hands_live_view_slot_to_waiting_fifth_agent() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let mut cmd = env.command(&daemon_bin());
    desktop.apply(&mut cmd);
    cmd.env("HYPR_COMPUTER_IDLE_RELEASE_MS", "1000");
    let daemon = Daemon::spawn(&env, cmd, "daemon.log");

    let mut four = agents(&env, 1, 4);
    desktop.wait_for_views(4);

    // Sessions open on the first tool call (#265), so refreshing agents 1..4
    // right before agent 5's first screenshot keeps all four well inside the
    // 1000ms idle window even while session 5 cold-starts its screen.
    let mut fifth = Shim::start(&env);
    for agent in &mut four {
        agent.screenshot();
    }
    wait_for_view_titles(
        &mut desktop,
        |titles| titles.len() == 4,
        "all four initial views to be open",
        &daemon,
    );

    fifth.initialize_as("agent-5");
    assert_eq!(fifth.screenshot().width, 1280);
    let before_idle = view_titles(&mut desktop);
    assert_eq!(before_idle.len(), 4, "expected 4 views: {before_idle:?}");
    assert!(
        !before_idle.contains(&"agent-5 (session 5)".to_owned()),
        "agent-5 should initially wait for a slot: {before_idle:?}"
    );

    // Leave agent 1 completely idle while keeping agents 2..4 active until
    // agent 1 automatically hands its slot over to agent 5.
    let end = Instant::now() + TIMEOUT;
    let mut last_ping = Instant::now();
    let handed_off = loop {
        let titles = view_titles(&mut desktop);
        if titles.iter().any(|t| t == "agent-5 (session 5)") {
            break titles;
        }
        assert!(
            Instant::now() < end,
            "idle agent never handed its live-view slot to waiting agent-5; views: {titles:?}\ndaemon log:\n{}",
            daemon.log()
        );
        if last_ping.elapsed() >= Duration::from_millis(250) {
            for active in &mut four[1..] {
                active.screenshot();
            }
            last_ping = Instant::now();
        }
        thread::sleep(Duration::from_millis(25));
    };

    assert!(
        handed_off.len() <= 4,
        "at most 4 views should be open at once: {handed_off:?}"
    );
    assert!(
        !handed_off.contains(&"agent-1 (session 1)".to_owned()),
        "idle agent-1 should have released its view to agent-5: {handed_off:?}"
    );
    assert!(
        !desktop
            .hyprland
            .view_requests()
            .contains(&SHOW_VIEWS.to_owned()),
        "automatic idle handoff must stay silent on workspace 10"
    );
    // Agent 1's MCP session remains alive even after its live view slot was handed off.
    assert_eq!(four[0].screenshot().width, 1280);
}

#[test]
fn first_tool_call_immediately_after_initialize_succeeds_without_still_starting() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::start(&env);
    shim.initialize();

    // 0ms sleep after initialize + notifications/initialized: must succeed on the very first try.
    let raw = shim.request("tools/call", json!({"name": "screenshot", "arguments": {}}));
    assert!(
        !is_error_response(&raw),
        "first tool call right after initialize must wait briefly for cold screen startup instead of failing: {raw}"
    );
    assert!(
        !response_text(&raw).contains("still starting"),
        "unexpected still-starting text in reply: {raw}"
    );
    let shot = Image::from_result(&raw["result"]);
    assert_eq!((shot.width, shot.height), (1280, 800));
}

#[test]
fn genuinely_held_back_screen_still_fails_with_still_starting_after_grace_wait() {
    let env = Env::new();
    let go = env.path("go");
    let mut daemon = daemon_with_screen_held_back(&env, &go);
    let mut shim = Shim::start(&env);
    shim.initialize();

    // Without writing `go`, the screen stays held back well past the short grace wait.
    let shot_raw = shim.request("tools/call", json!({"name": "screenshot", "arguments": {}}));
    assert!(
        is_error_response(&shot_raw),
        "held-back screen must still fail after grace wait: {shot_raw}"
    );
    assert!(
        response_text(&shot_raw).contains("still starting"),
        "expected 'still starting' error when screen is genuinely held back: {shot_raw}"
    );

    let click_raw = shim.request(
        "tools/call",
        json!({"name": "click", "arguments": {"x": 100, "y": 100}}),
    );
    assert!(
        is_error_response(&click_raw),
        "input call on held-back screen must still fail: {click_raw}"
    );
    assert!(
        response_text(&click_raw).contains("still starting"),
        "expected 'still starting' on held-back click: {click_raw}"
    );
    assert!(daemon.is_running());

    // Once released, the screen comes up normally and screenshots succeed.
    fs::write(&go, "").unwrap();
    let shot = shim.screenshot();
    assert_eq!((shot.width, shot.height), (1280, 800));
}
