//! Black-box specs for web accessibility and agent-control speed upgrades:
//! - Chromium DevTools accessibility bridge (`controls`, `read_screen`, `press_control`)
//! - `press_control` steps inside `batch`
//! - `open_url` auto-dismissing `beforeunload` dialogs without stalling 22s
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

use std::time::{Duration, Instant};

use serde_json::json;
use spec26::web::Page;

#[test]
fn browser_web_page_supports_controls_read_screen_press_control_and_batch() {
    let mut a = spec26::Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page(
        "/form",
        Page::html(
            r#"<!doctype html>
<html><head><title>Web A11y Form</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>Launch Control</h1>
  <p id="status">Idle</p>
  <label for="project">Project Name</label>
  <input id="project" aria-label="Project Name" type="text" value="" />
  <label for="token">API Password</label>
  <input id="token" aria-label="API Password" type="password" value="hunter2" />
  <button id="go" onclick="document.getElementById('status').textContent = 'Saved: ' + document.getElementById('project').value">Save Project</button>
</body></html>"#,
        ),
    );

    a.shim.open(&a.web.url("/form"));

    let read = a.shim.call("read_screen", json!({}));
    assert!(!read.is_error(), "read_screen failed: {}", read.raw);
    assert!(
        read.text().contains("Launch Control") && read.text().contains("Idle"),
        "read_screen should read web page text: {}",
        read.text()
    );
    assert!(
        !read.text().contains("hunter2"),
        "read_screen must never expose password field values: {}",
        read.text()
    );

    let controls = a.shim.call("controls", json!({}));
    assert!(!controls.is_error(), "controls failed: {}", controls.raw);
    let listed = controls.text();
    assert!(
        listed.contains("Project Name") && listed.contains("Save Project"),
        "controls should list web inputs and buttons: {listed}"
    );
    assert!(
        !listed.contains("hunter2"),
        "controls must never leak password values: {listed}"
    );

    // Refuses to fill a password/secret web input.
    let refused = a.shim.call(
        "press_control",
        json!({"name": "API Password", "text": "nope"}),
    );
    assert!(
        refused.is_error(),
        "must refuse filling password web field: {}",
        refused.raw
    );

    // Fill the textbox and press the Save button in a single `batch` call.
    let batched = a.shim.call(
        "batch",
        json!({
            "steps": [
                {"action": "press_control", "name": "Project Name", "text": "Atlas"},
                {"action": "press_control", "name": "Save Project"}
            ],
            "screenshot": false
        }),
    );
    assert!(
        !batched.is_error(),
        "batch with press_control failed: {}",
        batched.raw
    );

    let after = a.shim.call("read_screen", json!({}));
    assert!(
        after.text().contains("Saved: Atlas"),
        "expected updated page status after batched press_control: {}",
        after.text()
    );
}

#[test]
fn open_url_dismisses_beforeunload_dialog_without_stalling() {
    let mut a = spec26::Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page(
        "/dirty",
        Page::html(
            r#"<!doctype html>
<html><head><title>Dirty Page</title></head>
<body style="margin:0;height:100vh;background:#c0392b">
  <button id="edit" style="width:200px;height:80px">Edit</button>
  <script>
    window.addEventListener('beforeunload', (e) => {
      e.preventDefault();
      e.returnValue = '';
    });
  </script>
</body></html>"#,
        ),
    );
    a.web
        .page("/clean", Page::solid("Clean Page", spec26::GREEN, ""));

    a.shim.open(&a.web.url("/dirty"));
    // User gesture activates Chromium's beforeunload prompt.
    let clicked = a.shim.call("click", json!({"x": 100, "y": 140}));
    assert!(!clicked.is_error(), "{}", clicked.raw);

    let started = Instant::now();
    let opened = a.shim.open(&a.web.url("/clean"));
    let took = started.elapsed();

    assert!(
        took < Duration::from_secs(8),
        "open_url stalled on beforeunload dialog ({took:?}): {}",
        opened.text()
    );
    assert!(
        a.shim.screenshot().shows(spec26::GREEN),
        "browser did not navigate to /clean after beforeunload"
    );
}
