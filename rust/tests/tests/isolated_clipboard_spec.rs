//! Feature #10: isolated per-screen clipboard (`read_clipboard` and `type(paste: true)`).
//!
//! Verifies tool schemas, read-only enforcement, action-log redaction of
//! `type(paste: true)` (alone and in `batch`), UTF-8 multi-line JSON round-trip
//! with real Wayland clients, Chromium `<textarea>`, and `foot` terminal
//! (`ctrl+shift+v`), non-blocking client-selection reads, truncation, and
//! strict host-clipboard isolation across takeover and handback.
#![forbid(unsafe_code)]
#![allow(clippy::duplicate_mod)]

#[path = "../spec25/mod.rs"]
mod spec25;
#[path = "../spec26/mod.rs"]
mod spec26;
#[path = "../spec30/mod.rs"]
mod spec30;
#[path = "../spec31/mod.rs"]
mod spec31;
#[path = "../spec34/mod.rs"]
mod spec34;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use spec26::web::Page;
use spec30::clip::Clip;

const SETTLE: Duration = Duration::from_millis(400);

fn first_text(raw: &Value) -> &str {
    raw["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no text block in {raw}"))
}

#[test]
fn clipboard_tools_schema_order_hints_and_validation() {
    let env = support::Env::new();
    let _daemon = support::Daemon::start(&env);
    let mut shim = support::agent(&env);

    let list = shim.request("tools/list", json!({}));
    let tools = list["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools/list failed: {list}"));
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        names.last(),
        Some(&"batch"),
        "batch must stay last: {names:?}"
    );
    assert!(
        !names.contains(&"set_clipboard"),
        "set_clipboard must be removed in favor of type(paste: true): {names:?}"
    );

    let batch_pos = names.iter().position(|&n| n == "batch").unwrap();
    let read_pos = names
        .iter()
        .position(|&n| n == "read_clipboard")
        .unwrap_or_else(|| panic!("missing read_clipboard in {names:?}"));
    assert!(read_pos < batch_pos, "read_clipboard must precede batch");

    let find = |name: &str| {
        tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"))
    };

    let read_tool = find("read_clipboard");
    assert_eq!(read_tool["annotations"]["readOnlyHint"], json!(true));
    assert_eq!(
        read_tool["inputSchema"]["properties"]["max_chars"]["type"],
        json!("integer")
    );
    assert_eq!(
        read_tool["inputSchema"]["properties"]["max_chars"]["minimum"],
        json!(1)
    );
    assert_eq!(
        read_tool["inputSchema"]["properties"]["max_chars"]["maximum"],
        json!(64000)
    );
    assert_eq!(
        read_tool["inputSchema"]["properties"]["max_chars"]["default"],
        json!(16000)
    );
    assert!(
        read_tool["inputSchema"]["properties"]
            .get("screenshot")
            .is_none()
    );

    let type_tool = find("type");
    assert_eq!(type_tool["annotations"]["readOnlyHint"], json!(false));
    assert_eq!(
        type_tool["inputSchema"]["properties"]["text"]["type"],
        json!("string")
    );
    assert_eq!(
        type_tool["inputSchema"]["properties"]["paste"]["type"],
        json!("boolean")
    );
    assert_eq!(
        type_tool["inputSchema"]["properties"]["paste"]["default"],
        json!(false)
    );
    assert_eq!(
        type_tool["inputSchema"]["properties"]["screenshot"]["type"],
        json!("boolean")
    );
    assert_eq!(type_tool["inputSchema"]["required"], json!(["text"]));

    // Invalid arguments return JSON-RPC -32602 invalid params.
    for bad in [
        json!({"max_chars": 0}),
        json!({"max_chars": 64001}),
        json!({"max_chars": -5}),
        json!({"max_chars": "100"}),
    ] {
        let resp = shim.request(
            "tools/call",
            json!({"name": "read_clipboard", "arguments": bad}),
        );
        assert_eq!(resp["error"]["code"], json!(-32602), "{resp}");
    }

    for bad in [
        json!({"text": "hi", "paste": "yes"}),
        json!({"text": "hi", "paste": 1}),
        json!({"text": "", "paste": true}),
        json!({"text": "a".repeat(65 * 1024), "paste": true}),
    ] {
        let resp = shim.request("tools/call", json!({"name": "type", "arguments": bad}));
        assert_eq!(resp["error"]["code"], json!(-32602), "{resp}");
    }
}

#[test]
fn read_only_allows_read_clipboard_and_refuses_type_paste() {
    let mut world = spec31::World::new();
    let mut agent = world.agent("clip-ro");
    let _notes = agent.launch(&world.env, "notes", (spec31::GREEN, spec31::BLUE));

    world.user_runs(&["allow", "--read-only"]);

    let read = agent.shim.call("read_clipboard", json!({}));
    assert!(
        !read.is_error(),
        "read_clipboard must work in read-only mode: {}",
        read.raw
    );

    let paste = agent
        .shim
        .call("type", json!({"text": "blocked-under-ro", "paste": true}));
    spec31::assert_refused(&paste, "read-only", "type(paste: true) in read-only mode");

    world.user_runs(&["allow", "--off"]);
    agent
        .shim
        .ok("type", json!({"text": "allowed-after-off", "paste": true}));
    let after = agent.shim.ok("read_clipboard", json!({}));
    assert_eq!(first_text(&after.raw), "allowed-after-off");
}

#[test]
fn type_paste_text_is_redacted_in_action_log() {
    let secret_ok = "hcClipSecret_9xK4mP2q_🚀";
    let secret_stopped = "hcClipStopped_7wN3vR8z";
    let secret_batch = "hcClipBatch_5tM8kL1p";

    let mut world = spec34::World::new();
    let mut a = world.agent("clip-log");
    a.probe.wait_keyboard_focus();
    let start = world.after_setup(1);

    a.shim.ok("type", json!({"text": secret_ok, "paste": true}));
    let read = a.shim.ok("read_clipboard", json!({}));
    assert_eq!(first_text(&read.raw), secret_ok);

    world.user_runs(&["stop", "clip-log"]);
    let stopped = a
        .shim
        .call("type", json!({"text": secret_stopped, "paste": true}));
    spec34::assert_stopped(&stopped, "type(paste: true) while stopped");
    world.user_runs(&["resume", "clip-log"]);

    a.shim.ok(
        "batch",
        json!({
            "steps": [{"action": "type", "text": secret_batch, "paste": true}],
            "screenshot": false
        }),
    );
    let read_batch = a.shim.ok("read_clipboard", json!({}));
    assert_eq!(first_text(&read_batch.raw), secret_batch);

    let records = world.wait_records(1, start + 6);
    let type_ok_rec = records[start..]
        .iter()
        .find(|r| {
            r.tool() == "type"
                && r.result() == "ok"
                && r.arguments()["text"] == json!({"characters": secret_ok.chars().count()})
        })
        .unwrap_or_else(|| panic!("missing ok type(paste) record: {records:#?}"));
    assert_eq!(
        type_ok_rec.arguments()["paste"],
        json!(true),
        "type(paste: true) may keep boolean paste flag in log: {}",
        type_ok_rec.value
    );

    let type_stopped_rec = records[start..]
        .iter()
        .find(|r| r.tool() == "type" && r.result() == "stopped")
        .unwrap_or_else(|| panic!("missing stopped type(paste) record: {records:#?}"));
    assert_eq!(
        type_stopped_rec.arguments()["text"],
        json!({"characters": secret_stopped.chars().count()}),
        "stopped type(paste: true) must redact text too: {}",
        type_stopped_rec.value
    );
    assert_eq!(type_stopped_rec.arguments()["paste"], json!(true));

    let batch_rec = records[start..]
        .iter()
        .find(|r| r.tool() == "batch" && r.result() == "ok")
        .unwrap_or_else(|| panic!("missing batch record: {records:#?}"));
    assert_eq!(
        batch_rec.arguments()["steps"][0]["text"],
        json!({"characters": secret_batch.chars().count()}),
        "batch type(paste: true) step must redact text: {}",
        batch_rec.value
    );
    assert_eq!(batch_rec.arguments()["steps"][0]["paste"], json!(true));

    for secret in [secret_ok, secret_stopped, secret_batch] {
        spec34::assert_nowhere(
            &world.everything(),
            secret,
            &world.daemon_output(),
            "type(paste: true) secret",
        );
    }
}

#[test]
fn roundtrip_utf8_multiline_json_client_copy_and_truncation() {
    let mut w = spec30::World::new();
    let mut agent = w.bare_agent("clip-rt");
    let clip = Clip::start(&w.desk.screen(1));

    // Empty initially.
    let empty = agent.ok("read_clipboard", json!({}));
    assert!(
        first_text(&empty.raw).to_lowercase().contains("empty"),
        "expected empty clipboard notice: {}",
        empty.raw
    );

    // Agent pastes multi-line Unicode JSON via type(paste: true); both read_clipboard
    // and a real Wayland client receive it verbatim.
    let payload = "{\n  \"greeting\": \"héllo 🚀 日本語\",\n  \"escaped\": \"a\\\\nb\\t\\\"ok\\\"\",\n  \"items\": [1, 2, 3]\n}";
    let pasted = agent.ok("type", json!({"text": payload, "paste": true}));
    assert!(
        first_text(&pasted.raw).contains("ctrl+v"),
        "non-terminal app should paste with ctrl+v: {}",
        pasted.raw
    );

    let read_back = agent.ok("read_clipboard", json!({}));
    assert_eq!(first_text(&read_back.raw), payload);
    assert!(
        spec30::wait_until(spec30::TIMEOUT, || clip.paste().as_deref() == Some(payload)),
        "Wayland client paste mismatch: {:?}",
        clip.paste()
    );

    // Clean UTF-8 char-boundary truncation on multi-byte characters, plus screenshot: true.
    let multi = "🚀🎉日本語abc";
    let with_shot = agent.ok(
        "type",
        json!({"text": multi, "paste": true, "screenshot": true}),
    );
    let has_image = with_shot.raw["result"]["content"]
        .as_array()
        .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "image"));
    assert!(
        has_image,
        "type(paste: true, screenshot: true) must return an image: {}",
        with_shot.raw
    );
    let truncated = agent.ok("read_clipboard", json!({"max_chars": 4}));
    let truncated_text = first_text(&truncated.raw);
    assert!(
        truncated_text.starts_with("🚀🎉日本"),
        "expected clean 4-char UTF-8 prefix: {truncated_text:?}"
    );
    assert!(
        truncated_text.contains("truncated"),
        "expected truncation notice: {truncated_text:?}"
    );

    // Client-owned wl_data_source selection -> read_clipboard reads asynchronously without deadlocking.
    let from_client = "copied-from-wayland-client\nline2 € 🚀 日本語";
    clip.copy(from_client);
    let read_client = agent.ok("read_clipboard", json!({}));
    assert_eq!(first_text(&read_client.raw), from_client);
}

#[test]
fn clipboard_stays_strictly_isolated_from_host_across_takeover_and_handback() {
    let mut w = spec30::World::new();
    let mut agent = w.bare_agent("clip-iso");
    let clip = Clip::start(&w.desk.screen(1));

    // Host copies secret before takeover: agent cannot read it.
    w.desk.host.copy("host-secret-before");
    thread::sleep(SETTLE);
    let before_read = agent.ok("read_clipboard", json!({}));
    assert!(
        !before_read.text().contains("host-secret-before"),
        "host clipboard leaked to read_clipboard before takeover: {}",
        before_read.raw
    );

    // Agent pastes on its isolated screen: never leaks to host.
    agent.ok(
        "type",
        json!({"text": "agent-secret-before", "paste": true}),
    );
    assert!(
        spec30::wait_until(spec30::TIMEOUT, || {
            clip.paste().as_deref() == Some("agent-secret-before")
        }),
        "agent type(paste: true) should reach screen client: {:?}",
        clip.paste()
    );
    thread::sleep(SETTLE);
    assert_eq!(
        w.desk.host.paste().as_deref(),
        Some("host-secret-before"),
        "agent type(paste: true) leaked to host desktop clipboard"
    );

    // Takeover joins host -> screen for the user; host stays unaffected by agent's prior paste.
    w.user_clicks(1, 640.0, 400.0);
    assert!(
        spec30::wait_until(spec30::TIMEOUT, || {
            clip.paste().as_deref() == Some("host-secret-before")
        }),
        "takeover should expose host clipboard to user on screen: {:?}",
        clip.paste()
    );
    w.desk.host.copy("host-secret-during");
    assert!(
        spec30::wait_until(spec30::TIMEOUT, || {
            clip.paste().as_deref() == Some("host-secret-during")
        }),
        "host clipboard update during takeover should reach screen: {:?}",
        clip.paste()
    );

    // Handback parts and clears the screen clipboard: agent cannot read host contents.
    w.user_gives();
    let after_handback = agent.ok("read_clipboard", json!({}));
    assert!(
        !after_handback.text().contains("host-secret-before")
            && !after_handback.text().contains("host-secret-during"),
        "host clipboard leaked to read_clipboard after handback: {}",
        after_handback.raw
    );

    // Further host copies stay invisible to read_clipboard, and agent paste never touches host.
    w.desk.host.copy("host-secret-after");
    thread::sleep(SETTLE);
    let after_copy = agent.ok("read_clipboard", json!({}));
    assert!(
        !after_copy.text().contains("host-secret-after"),
        "host copy after handback leaked to read_clipboard: {}",
        after_copy.raw
    );

    agent.ok("type", json!({"text": "agent-secret-after", "paste": true}));
    thread::sleep(SETTLE);
    assert_eq!(
        w.desk.host.paste().as_deref(),
        Some("host-secret-after"),
        "agent type(paste: true) after handback leaked to host clipboard"
    );
}

#[test]
fn chromium_textarea_paste_in_one_call_and_copy_to_read_clipboard() {
    let mut a = spec26::Agent::start();
    if !a.has_browser() {
        return;
    }

    let copy_source = "copied-from-chromium\nline2: €42 🚀 日本語";
    let html = format!(
        r#"<!doctype html>
<html><head><meta charset="utf-8"><title>Clipboard Test</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <label for="paste-box">Paste Box</label>
  <textarea id="paste-box" aria-label="Paste Box" rows="5" cols="60"></textarea>
  <button id="dump" onclick="document.getElementById('out').textContent = 'VALUE:' + JSON.stringify(document.getElementById('paste-box').value)">Dump</button>
  <label for="copy-box">Copy Source</label>
  <textarea id="copy-box" aria-label="Copy Source" rows="4" cols="60">{copy_source}</textarea>
  <pre id="out">EMPTY</pre>
</body></html>"#
    );
    a.web.page("/clip", Page::html(&html));
    let url = a.web.url("/clip");
    a.shim.open(&url);

    let read_dumped = |a: &mut spec26::Agent| -> String {
        let read = a.shim.ok("read_screen", json!({}));
        let screen_text = read.text();
        let json_str = screen_text
            .lines()
            .find_map(|line| line.split_once("VALUE:").map(|(_, v)| v.trim()))
            .unwrap_or_else(|| panic!("no VALUE: marker in read_screen output:\n{screen_text}"));
        serde_json::from_str(json_str)
            .unwrap_or_else(|e| panic!("invalid JSON string {json_str:?}: {e}"))
    };

    // Single-call paste via type(text, paste: true).
    let payload = "{\n  \"mode\": \"clipboard\",\n  \"unicode\": \"café 🚀 日本語\"\n}";
    a.shim.ok("press_control", json!({"name": "Paste Box"}));
    let reply = a.shim.ok("type", json!({"text": payload, "paste": true}));
    assert!(
        first_text(&reply.raw).contains("ctrl+v"),
        "browser paste should use ctrl+v: {}",
        reply.raw
    );
    a.shim.ok("press_control", json!({"name": "Dump"}));
    assert_eq!(
        read_dumped(&mut a),
        payload,
        "Chromium textarea did not paste verbatim in one type(paste: true) call"
    );

    // Same inside a batch step.
    let batch_payload = "fn main() {\n    println!(\"batch 🚀\");\n}";
    a.shim.ok(
        "batch",
        json!({
            "steps": [
                {"action": "press_control", "name": "Paste Box"},
                {"action": "key", "keys": "ctrl+a"},
                {"action": "type", "text": batch_payload, "paste": true},
                {"action": "press_control", "name": "Dump"}
            ],
            "screenshot": false
        }),
    );
    assert_eq!(
        read_dumped(&mut a),
        batch_payload,
        "Chromium textarea did not paste verbatim inside batch"
    );

    // Copy from Chromium textarea into isolated screen clipboard and read via read_clipboard.
    a.shim.ok("press_control", json!({"name": "Copy Source"}));
    a.shim.ok(
        "batch",
        json!({
            "steps": [
                {"action": "key", "keys": "ctrl+a"},
                {"action": "key", "keys": "ctrl+c"}
            ],
            "screenshot": false
        }),
    );
    let got = a.shim.ok("read_clipboard", json!({}));
    assert_eq!(
        first_text(&got.raw),
        copy_source,
        "read_clipboard did not return text copied from Chromium"
    );
}

#[test]
fn foot_terminal_paste_uses_ctrl_shift_v_in_one_call() {
    let env = spec25::Env::new();
    let _daemon = spec25::Daemon::start(&env);
    let mut shim = spec25::Shim::ready(&env);
    let out = env.path("pasted.txt");
    if spec25::launch_foot(&mut shim, &format!("cat > '{}'", out.display())).is_none() {
        return;
    }

    let payload = "line1: héllo 🚀\nline2: {\"mode\": \"paste\"}\n";
    let reply = shim.ok("type", json!({"text": payload, "paste": true}));
    assert!(
        first_text(&reply.raw).contains("ctrl+shift+v"),
        "terminal paste should automatically use ctrl+shift+v: {}",
        reply.raw
    );
    assert_eq!(spec25::wait_for_file(&out, payload), payload);
}
