//! End-to-end black-box specs for browser & accessibility fixes:
//! - Issue #231: Multi-tab browser tracking (`target="_blank"`, `window.open()`, `ctrl+t`/`ctrl+w`, private windows)
//! - Issue #232: Native AT-SPI2 fixes (GTK4 window coords on Pinta, active/modal dialogs & Writer text on LibreOffice)
//! - Issue #235: Stale control ID refusal & fast JS dialog handling on `open_url`, `controls`, `read_screen`, `press_control`
//! - Issue #237: 6 web a11y gaps (tighter `is_secret_name`, same-origin iframes, plain `contenteditable`, `<select>`/`<option>`, sticky-header occlusion, `controls(role=...)` normalization)
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use spec26::web::Page;
use spec26::{Agent, BLUE, ORANGE, YELLOW};

fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn has_dbus_daemon() -> bool {
    Command::new("dbus-daemon")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Parses the 1-based numeric control ID from the first line in `controls` output containing `needle`.
fn find_control_id(listed: &str, needle: &str) -> Option<u32> {
    listed
        .lines()
        .find(|line| line.contains(needle))
        .and_then(|line| line.split_whitespace().next())
        .and_then(|tok| tok.parse::<u32>().ok())
}

/// Parses all `@x,y` coordinates from a `controls` listing.
fn parse_coords(listed: &str) -> Vec<(u32, u32)> {
    listed
        .lines()
        .filter_map(|line| {
            let at = line.split_whitespace().find(|tok| tok.starts_with('@'))?;
            let (xs, ys) = at.trim_start_matches('@').split_once(',')?;
            Some((xs.parse().ok()?, ys.parse().ok()?))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Issue #231: Multi-tab browser tracking
// ---------------------------------------------------------------------------

#[test]
fn issue_231_multi_tab_tracking_blank_popup_ctrl_t_and_private() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/tab1",
        Page::html(
            r#"<!doctype html>
<html><head><title>Tab One</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>Tab One Heading</h1>
  <a id="blank-link" href="/tab2" target="_blank" style="display:inline-block;padding:12px 20px;background:#2980b9;color:#fff">Open Tab Two</a>
  <button id="popup-btn" onclick="window.open('/popup', 'hc_popup', 'popup,width=640,height=480')">Open Popup Window</button>
</body></html>"#,
        ),
    );
    a.web.page(
        "/tab2",
        Page::html(
            r#"<!doctype html>
<html><head><title>Tab Two</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>Tab Two Heading</h1>
  <p id="t2-status">Tab2 Idle</p>
  <button id="t2-action" style="margin-top:40px;padding:12px 24px" onclick="document.getElementById('t2-status').textContent='Tab2 Clicked OK'">Trigger Tab2</button>
</body></html>"#,
        ),
    );
    a.web.page(
        "/popup",
        Page::html(
            r#"<!doctype html>
<html><head><title>Popup Page</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>Popup Window Heading</h1>
  <p id="pop-status">Popup Idle</p>
  <button id="pop-action" onclick="document.getElementById('pop-status').textContent='Popup Clicked OK'">Popup Action</button>
</body></html>"#,
        ),
    );
    a.web
        .page("/private-tab", Page::solid("Private Tab", YELLOW, ""));
    a.web
        .page("/normal-back", Page::solid("Normal Back", BLUE, ""));

    // 1. Open Tab 1 and follow target="_blank" to Tab 2.
    a.shim.open(&a.web.url("/tab1"));
    let pressed = a
        .shim
        .call("press_control", json!({"name": "Open Tab Two"}));
    assert!(
        !pressed.is_error(),
        "click target=_blank failed: {}",
        pressed.raw
    );
    a.web.wait_for("/tab2");
    thread::sleep(Duration::from_millis(300));

    let read2 = a.shim.call("read_screen", json!({}));
    assert!(
        !read2.is_error(),
        "read_screen on Tab 2 failed: {}",
        read2.raw
    );
    assert!(
        read2.text().contains("Tab Two Heading"),
        "read_screen stayed pinned to Tab 1 instead of Tab 2: {}",
        read2.text()
    );

    let controls2 = a.shim.call("controls", json!({}));
    assert!(
        !controls2.is_error() && controls2.text().contains("Trigger Tab2"),
        "controls did not discover Tab 2 button: {}",
        controls2.text()
    );
    // Verify Y coord on Tab 2 is below browser chrome (not -87px shifted).
    let tab2_coords = parse_coords(&controls2.text());
    assert!(
        tab2_coords.iter().any(|&(_, y)| y > 100),
        "Tab 2 button coordinates look shifted/invalid: {tab2_coords:?}\n{}",
        controls2.text()
    );

    let click2 = a
        .shim
        .call("press_control", json!({"name": "Trigger Tab2"}));
    assert!(
        !click2.is_error(),
        "press_control on Tab 2 failed: {}",
        click2.raw
    );
    let after2 = a.shim.call("read_screen", json!({}));
    assert!(
        after2.text().contains("Tab2 Clicked OK"),
        "Tab 2 button click missed (shifted coords or wrong tab): {}",
        after2.text()
    );

    // 2. Open a new tab with ctrl+t and close both new tabs with ctrl+w -> returns cleanly to Tab 1.
    a.shim.ok("key", json!({"keys": "ctrl+t"}));
    thread::sleep(Duration::from_millis(250));
    a.shim.ok("key", json!({"keys": "ctrl+w"}));
    thread::sleep(Duration::from_millis(200));
    a.shim.ok("key", json!({"keys": "ctrl+w"}));
    thread::sleep(Duration::from_millis(300));

    let back1 = a.shim.call("read_screen", json!({}));
    assert!(
        !back1.is_error() && back1.text().contains("Tab One Heading"),
        "after closing Tab 2, read_screen should recover to Tab 1: {}",
        back1.text()
    );

    // 3. Open popup via window.open() and interact with it.
    let open_pop = a
        .shim
        .call("press_control", json!({"name": "Open Popup Window"}));
    assert!(
        !open_pop.is_error(),
        "click Open Popup failed: {}",
        open_pop.raw
    );
    a.web.wait_for("/popup");
    thread::sleep(Duration::from_millis(350));

    let read_pop = a.shim.call("read_screen", json!({}));
    assert!(
        !read_pop.is_error() && read_pop.text().contains("Popup Window Heading"),
        "read_screen did not switch to window.open popup: {}",
        read_pop.text()
    );
    let click_pop = a
        .shim
        .call("press_control", json!({"name": "Popup Action"}));
    assert!(
        !click_pop.is_error(),
        "press_control on popup failed: {}",
        click_pop.raw
    );
    let after_pop = a.shim.call("read_screen", json!({}));
    assert!(
        after_pop.text().contains("Popup Clicked OK"),
        "popup button click failed: {}",
        after_pop.text()
    );
    a.shim.ok("key", json!({"keys": "ctrl+w"}));
    thread::sleep(Duration::from_millis(200));

    // 4. Verify open_url private: true vs normal window still works cleanly.
    a.shim.ok(
        "open_url",
        json!({"url": a.web.url("/private-tab"), "private": true}),
    );
    assert!(
        a.shim.screenshot().shows(YELLOW),
        "private window did not come to front"
    );
    a.shim.open(&a.web.url("/normal-back"));
    assert!(
        a.shim.screenshot().shows(BLUE),
        "normal window did not come back to front"
    );
}

// ---------------------------------------------------------------------------
// Issue #235: Stale control IDs & JS dialog stalls
// ---------------------------------------------------------------------------

#[test]
fn issue_235_stale_control_ids_are_refused_after_navigation_and_dom_removal() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/page-a",
        Page::html(
            r#"<!doctype html>
<html><head><title>Page A</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <p id="status">Initial</p>
  <button id="swap" style="display:block;margin-bottom:16px" onclick="
    const oldBtn = document.getElementById('ephemeral');
    if (oldBtn) oldBtn.remove();
    const trap = document.getElementById('trap');
    trap.style.display = 'inline-block';
  ">Remove Target</button>
  <div style="position:relative;height:60px">
    <button id="ephemeral" style="position:absolute;left:0;top:0;width:220px;height:48px">Ephemeral Button</button>
    <button id="trap" style="display:none;position:absolute;left:0;top:0;width:220px;height:48px" onclick="document.getElementById('status').textContent='TRAP CLICKED'">Dangerous Trap</button>
  </div>
</body></html>"#,
        ),
    );
    a.web.page(
        "/page-b",
        Page::html(
            r#"<!doctype html>
<html><head><title>Page B</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <p id="b-status">Safe</p>
  <button id="b-trap" style="width:300px;height:80px" onclick="document.getElementById('b-status').textContent='NAV TRAP CLICKED'">Page B Button</button>
</body></html>"#,
        ),
    );

    // 1. Stale ID after DOM removal without navigation must NOT fall back to stale pixel coords.
    a.shim.open(&a.web.url("/page-a"));
    let listed = a.shim.call("controls", json!({}));
    assert!(!listed.is_error(), "{}", listed.raw);
    let ephemeral_id = find_control_id(&listed.text(), "Ephemeral Button")
        .unwrap_or_else(|| panic!("missing Ephemeral Button in:\n{}", listed.text()));

    let swapped = a
        .shim
        .call("press_control", json!({"name": "Remove Target"}));
    assert!(!swapped.is_error(), "{}", swapped.raw);

    // Wait: press_control(name=...) refreshed the cache, so re-test the exact
    // case where controls was listed and then a click/JS removed the element
    // without refreshing controls!
    a.shim.open(&a.web.url("/page-a"));
    let listed2 = a.shim.call("controls", json!({}));
    let swap_coords = {
        let line = listed2
            .text()
            .lines()
            .find(|l| l.contains("Remove Target"))
            .unwrap_or("")
            .to_owned();
        parse_coords(&line)[0]
    };
    let ephemeral_id2 = find_control_id(&listed2.text(), "Ephemeral Button").unwrap();
    assert_eq!(ephemeral_id, ephemeral_id2);

    // Click Remove Target via raw coordinates so a11y cache still holds ephemeral_id2.
    a.shim
        .ok("click", json!({"x": swap_coords.0, "y": swap_coords.1}));

    let stale = a.shim.call("press_control", json!({"id": ephemeral_id2}));
    assert!(
        stale.is_error(),
        "press_control on removed DOM node must fail instead of clicking stale coords: {}",
        stale.raw
    );
    assert!(
        stale.text().contains("no longer on the page"),
        "expected clear stale-node error, got: {}",
        stale.text()
    );
    let check_a = a.shim.call("read_screen", json!({}));
    assert!(
        !check_a.text().contains("TRAP CLICKED"),
        "stale press_control clicked the trap button at cached coordinates: {}",
        check_a.text()
    );

    // 2. Stale ID after open_url navigation must be rejected cleanly.
    let before_nav = a.shim.call("controls", json!({}));
    let some_id = find_control_id(&before_nav.text(), "Remove Target").unwrap();
    a.shim.open(&a.web.url("/page-b"));
    let stale_after_nav = a.shim.call("press_control", json!({"id": some_id}));
    assert!(
        stale_after_nav.is_error(),
        "stale ID after open_url must be refused: {}",
        stale_after_nav.raw
    );
    let check_b = a.shim.call("read_screen", json!({}));
    assert!(
        !check_b.text().contains("NAV TRAP CLICKED"),
        "stale ID after navigation clicked Page B: {}",
        check_b.text()
    );
}

#[test]
fn issue_235_js_alert_on_open_url_returns_fast_and_a11y_reports_dialog_immediately() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/alert-on-load",
        Page::html(
            r#"<!doctype html>
<html><head><title>Alert Page</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>After Alert Heading</h1>
  <script>alert('Hello from load');</script>
  <button id="ok-after" onclick="confirm('Proceed with launch?')">Continue After Alert</button>
</body></html>"#,
        ),
    );
    // Warm up browser first so cold-start time doesn't skew the open_url timing.
    a.web.page("/warm", Page::solid("Warm", ORANGE, ""));
    a.shim.open(&a.web.url("/warm"));

    let t0 = Instant::now();
    let opened = a.shim.call(
        "open_url",
        json!({"url": a.web.url("/alert-on-load"), "screenshot": false}),
    );
    let open_elapsed = t0.elapsed();
    assert!(!opened.is_error(), "open_url failed: {}", opened.raw);
    assert!(
        open_elapsed < Duration::from_secs(6),
        "open_url stalled on JS alert ({open_elapsed:?}): {}",
        opened.text()
    );

    // controls, read_screen, and press_control must all return immediately (< 1.5s)
    // with a clear actionable message naming the dialog type and message.
    for (tool, args) in [
        ("controls", json!({})),
        ("read_screen", json!({})),
        ("press_control", json!({"name": "Continue After Alert"})),
    ] {
        let start = Instant::now();
        let reply = a.shim.call(tool, args);
        let took = start.elapsed();
        assert!(
            took < Duration::from_millis(1500),
            "{tool} stalled while JS alert was open ({took:?}): {}",
            reply.text()
        );
        assert!(
            reply.is_error(),
            "{tool} should report the open JS dialog as an error: {}",
            reply.raw
        );
        let msg = reply.text();
        assert!(
            msg.contains("JavaScript alert dialog") && msg.contains("Hello from load"),
            "{tool} gave misleading error instead of dialog info: {msg}"
        );
        assert!(
            msg.contains("Return") || msg.contains("Escape"),
            "{tool} dialog error should tell agent how to dismiss it: {msg}"
        );
    }

    // Dismiss the alert with Return; controls and read_screen immediately work again.
    a.shim.ok("key", json!({"keys": "Return"}));
    thread::sleep(Duration::from_millis(250));

    let read_after = a.shim.call("read_screen", json!({}));
    assert!(
        !read_after.is_error() && read_after.text().contains("After Alert Heading"),
        "read_screen failed after dismissing alert: {}",
        read_after.text()
    );
    let controls_after = a.shim.call("controls", json!({}));
    assert!(
        !controls_after.is_error() && controls_after.text().contains("Continue After Alert"),
        "controls failed after dismissing alert: {}",
        controls_after.text()
    );

    // Button-triggered JS confirm() dialog also returns fast and reports immediately.
    let t_btn = Instant::now();
    let clicked = a
        .shim
        .call("press_control", json!({"name": "Continue After Alert"}));
    assert!(!clicked.is_error(), "{}", clicked.raw);
    assert!(
        t_btn.elapsed() < Duration::from_secs(5),
        "press_control stalled on button-triggered confirm(): {:?}",
        t_btn.elapsed()
    );
    let t_confirm = Instant::now();
    let confirm_ctrl = a.shim.call("controls", json!({}));
    assert!(
        t_confirm.elapsed() < Duration::from_millis(1500),
        "controls stalled on button-triggered confirm(): {:?}",
        t_confirm.elapsed()
    );
    assert!(
        confirm_ctrl.is_error()
            && confirm_ctrl.text().contains("JavaScript confirm dialog")
            && confirm_ctrl.text().contains("Proceed with launch?"),
        "expected confirm dialog message, got: {}",
        confirm_ctrl.text()
    );
    a.shim.ok("key", json!({"keys": "Escape"}));
}

// ---------------------------------------------------------------------------
// Issue #237: 6 Web a11y gaps
// ---------------------------------------------------------------------------

#[test]
fn issue_237_secret_filtering_preserves_static_text_buttons_and_search_while_blocking_credentials()
{
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/secrets",
        Page::html(
            r##"<!doctype html>
<html><head><title>Security Docs</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>Password Reset Guide</h1>
  <p id="doc-text">Keep your API key and secret token safe at all times.</p>
  <p id="btn-status">Not clicked</p>
  <button id="show-pw" onclick="document.getElementById('btn-status').textContent='Show Password Clicked'">Show Password</button>
  <a id="sec-link" href="#secrets">Secrets Documentation</a>

  <input id="search-box" type="search" aria-label="Search passwords" value="" />
  <input id="docs-search" type="text" aria-label="Search docs for API key" value="" />

  <input id="real-pw" type="password" aria-label="Search" value="hunter2-secret-val" />
  <input id="auto-pw" type="text" autocomplete="current-password" aria-label="Docs" value="auto-secret-val" />
  <input id="api-key" type="text" aria-label="API key" value="sk-live-secret" />
  <input id="pin-field" type="text" aria-label="PIN" value="" />
  <input id="cvv-field" type="text" aria-label="CVV" value="" />
  <input id="secret-tok" type="text" aria-label="Secret token" value="" />
</body></html>"##,
        ),
    );

    a.shim.open(&a.web.url("/secrets"));

    // 1. read_screen preserves static text containing "Password", "API key", "secret",
    //    while NEVER leaking actual password/secret input values.
    let read = a.shim.call("read_screen", json!({}));
    assert!(!read.is_error(), "{}", read.raw);
    let rtxt = read.text();
    assert!(
        rtxt.contains("Password Reset Guide")
            && rtxt.contains("Keep your API key and secret token safe")
            && rtxt.contains("Show Password")
            && rtxt.contains("Secrets Documentation"),
        "read_screen dropped static text over-aggressively:\n{rtxt}"
    );
    assert!(
        !rtxt.contains("hunter2-secret-val")
            && !rtxt.contains("auto-secret-val")
            && !rtxt.contains("sk-live-secret"),
        "read_screen leaked secret input values:\n{rtxt}"
    );

    // 2. controls must NOT mark buttons or links as [secret], and must NOT leak secret values.
    let controls = a.shim.call("controls", json!({}));
    assert!(!controls.is_error(), "{}", controls.raw);
    let ctxt = controls.text();
    let show_pw_line = ctxt
        .lines()
        .find(|l| l.contains("Show Password"))
        .unwrap_or("");
    let link_line = ctxt
        .lines()
        .find(|l| l.contains("Secrets Documentation"))
        .unwrap_or("");
    assert!(
        !show_pw_line.is_empty() && !show_pw_line.contains("secret"),
        "button 'Show Password' was falsely marked [secret]: {show_pw_line}"
    );
    assert!(
        !link_line.is_empty() && !link_line.contains("secret"),
        "link 'Secrets Documentation' was falsely marked [secret]: {link_line}"
    );
    assert!(
        !ctxt.contains("hunter2-secret-val")
            && !ctxt.contains("auto-secret-val")
            && !ctxt.contains("sk-live-secret"),
        "controls leaked secret input values:\n{ctxt}"
    );

    // Clicking 'Show Password' button works cleanly.
    let clicked = a
        .shim
        .call("press_control", json!({"name": "Show Password"}));
    assert!(!clicked.is_error(), "{}", clicked.raw);
    assert!(
        a.shim
            .call("read_screen", json!({}))
            .text()
            .contains("Show Password Clicked")
    );

    // 3. Search inputs are NOT falsely blocked.
    for search_label in ["Search passwords", "Search docs for API key"] {
        let filled = a.shim.call(
            "press_control",
            json!({"name": search_label, "text": "oauth"}),
        );
        assert!(
            !filled.is_error(),
            "docs/search input {search_label:?} was falsely blocked: {}",
            filled.raw
        );
    }

    // 4. Real password fields (even with deceptive labels) and credential fields stay strictly blocked.
    for blocked in ["Search", "Docs", "API key", "PIN", "CVV", "Secret token"] {
        let refused = a
            .shim
            .call("press_control", json!({"name": blocked, "text": "attempt"}));
        assert!(
            refused.is_error(),
            "credential/password field {blocked:?} was NOT blocked: {}",
            refused.raw
        );
    }
}

#[test]
fn issue_237_same_origin_iframe_contenteditable_select_sticky_header_and_role_filter() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    // Same-origin iframe child page
    a.web.page(
        "/iframe-child",
        Page::html(
            r#"<!doctype html>
<html><body style="font-family:sans-serif;padding:16px;margin:0;background:#eef">
  <h2>Inside Frame Title</h2>
  <p id="frame-status">Frame Idle</p>
  <input id="frame-input" aria-label="Frame Note" type="text" value="" />
  <button id="frame-btn" onclick="document.getElementById('frame-status').textContent='Frame Saved: '+document.getElementById('frame-input').value">Save Frame</button>
</body></html>"#,
        ),
    );

    // Main page testing iframe, contenteditable, select/option, and role normalization
    a.web.page(
        "/rich-a11y",
        Page::html(
            r#"<!doctype html>
<html><head><title>Rich Web A11y</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>Rich Controls</h1>
  <p id="select-status">Theme: Light</p>

  <div id="scratch" contenteditable="true" aria-label="Scratchpad" style="border:1px solid #333;padding:8px;min-height:30px;width:260px">Initial draft</div>
  <div id="unlabeled-ce" contenteditable="true" style="border:1px solid #666;padding:8px;min-height:30px;width:260px">Unlabeled Draft</div>

  <label for="theme-sel">Theme</label>
  <select id="theme-sel" aria-label="Theme" onchange="document.getElementById('select-status').textContent='Theme: '+this.value+' (changed)'">
    <option value="Light">Light</option>
    <option value="Dark">Dark</option>
    <option value="Ocean">Ocean</option>
  </select>

  <label><input type="checkbox" aria-label="Accept Terms" /> Accept Terms</label>
  <label><input type="number" aria-label="Quantity" value="1" /> Quantity</label>

  <iframe id="child" src="/iframe-child" style="display:block;margin-top:40px;margin-left:80px;width:480px;height:200px;border:4px solid #333;padding:8px"></iframe>
</body></html>"#,
        ),
    );

    // Sticky-header occlusion page (both scrollable-out-from-under and permanently covered)
    a.web.page(
        "/sticky",
        Page::html(
            r#"<!doctype html>
<html><head><title>Sticky Header</title></head>
<body style="font-family:sans-serif;margin:0;height:2400px;background:#fff;color:#111">
  <header id="hdr" style="position:fixed;top:0;left:0;right:0;height:120px;background:#222;color:#fff;z-index:999;display:flex;align-items:center;padding-left:20px"
    onclick="document.getElementById('sticky-status').textContent='HEADER CLICKED'">
    Sticky Nav Bar
  </header>
  <button id="always-covered" style="position:absolute;top:20px;left:40px;width:200px;height:50px"
    onclick="document.getElementById('sticky-status').textContent='ALWAYS COVERED CLICKED'">Always Covered Button</button>
  <div style="padding-top:180px;padding-left:40px">
    <p id="sticky-status">Clean</p>
  </div>
  <button id="below-fold" style="position:absolute;top:900px;left:40px;width:240px;height:50px"
    onclick="document.getElementById('sticky-status').textContent='BELOW FOLD CLICKED'">Below Fold Button</button>
  <script>
    window.scrollTo(0, 880);
  </script>
</body></html>"#,
        ),
    );

    // --- Part A: iframe + contenteditable + select/option + role normalization ---
    a.shim.open(&a.web.url("/rich-a11y"));

    // 1. Same-origin iframe text appears in read_screen and controls can fill & click inside it.
    let read = a.shim.call("read_screen", json!({}));
    assert!(
        !read.is_error() && read.text().contains("Inside Frame Title"),
        "read_screen missed same-origin iframe text:\n{}",
        read.text()
    );
    let all_controls = a.shim.call("controls", json!({}));
    assert!(!all_controls.is_error(), "{}", all_controls.raw);
    let listed = all_controls.text();
    assert!(
        listed.contains("Frame Note") && listed.contains("Save Frame"),
        "controls missed same-origin iframe controls:\n{listed}"
    );
    let fill_frame = a.shim.call(
        "press_control",
        json!({"name": "Frame Note", "text": "Hello Iframe"}),
    );
    assert!(
        !fill_frame.is_error(),
        "fill iframe input failed: {}",
        fill_frame.raw
    );
    let click_frame = a.shim.call("press_control", json!({"name": "Save Frame"}));
    assert!(
        !click_frame.is_error(),
        "click iframe button failed: {}",
        click_frame.raw
    );
    let after_frame = a.shim.call("read_screen", json!({}));
    assert!(
        after_frame.text().contains("Frame Saved: Hello Iframe"),
        "iframe button click did not update iframe state:\n{}",
        after_frame.text()
    );

    // 2. Plain <div contenteditable="true"> appears as editable text and can be filled.
    assert!(
        listed.contains("Scratchpad"),
        "plain contenteditable div missing from controls:\n{listed}"
    );
    let fill_ce = a.shim.call(
        "press_control",
        json!({"name": "Scratchpad", "text": "Edited ContentEditable"}),
    );
    assert!(
        !fill_ce.is_error(),
        "fill contenteditable failed: {}",
        fill_ce.raw
    );
    let after_ce = a.shim.call("read_screen", json!({}));
    assert!(
        after_ce.text().contains("Edited ContentEditable"),
        "contenteditable text was not updated:\n{}",
        after_ce.text()
    );

    // Unlabeled plain <div contenteditable="true"> also appears as editable text and can be filled by ID.
    let unlabeled_id = find_control_id(&listed, "Unlabeled Draft").unwrap_or_else(|| {
        panic!("unlabeled contenteditable div missing from controls:\n{listed}")
    });
    let fill_unlabeled = a.shim.call(
        "press_control",
        json!({"id": unlabeled_id, "text": "Filled Unlabeled CE"}),
    );
    assert!(
        !fill_unlabeled.is_error(),
        "fill unlabeled contenteditable failed: {}",
        fill_unlabeled.raw
    );
    let after_unlabeled = a.shim.call("read_screen", json!({}));
    assert!(
        after_unlabeled.text().contains("Filled Unlabeled CE"),
        "unlabeled contenteditable text was not updated:\n{}",
        after_unlabeled.text()
    );

    // 3. <select> filling via text="..." and pressing <option> directly.
    let fill_sel = a
        .shim
        .call("press_control", json!({"name": "Theme", "text": "Dark"}));
    assert!(
        !fill_sel.is_error(),
        "fill <select> failed: {}",
        fill_sel.raw
    );
    let after_sel = a.shim.call("read_screen", json!({}));
    assert!(
        after_sel.text().contains("Theme: Dark (changed)"),
        "<select> fill did not fire change event:\n{}",
        after_sel.text()
    );

    // Press <option> "Ocean" directly.
    let press_opt = a.shim.call("press_control", json!({"name": "Ocean"}));
    assert!(
        !press_opt.is_error(),
        "press <option> failed: {}",
        press_opt.raw
    );
    let after_opt = a.shim.call("read_screen", json!({}));
    assert!(
        after_opt.text().contains("Theme: Ocean (changed)"),
        "<option> press did not update <select> and fire change:\n{}",
        after_opt.text()
    );

    // 4. controls(role=...) normalization: checkbox, check-box, combobox, spinbutton.
    for (role_query, expected) in [
        ("checkbox", "Accept Terms"),
        ("check-box", "Accept Terms"),
        ("check_box", "Accept Terms"),
        ("combobox", "Theme"),
        ("spinbutton", "Quantity"),
    ] {
        let filtered = a.shim.call("controls", json!({"role": role_query}));
        assert!(
            !filtered.is_error() && filtered.text().contains(expected),
            "controls(role={role_query:?}) should find {expected:?}, got:\n{}",
            filtered.text()
        );
    }

    // --- Part B: Sticky-header occlusion ---
    a.shim.open(&a.web.url("/sticky"));

    // Scrollable button currently positioned right under the fixed 120px header (scrollY=880, top=900 -> vy=20px).
    let click_below = a
        .shim
        .call("press_control", json!({"name": "Below Fold Button"}));
    assert!(!click_below.is_error(), "{}", click_below.raw);
    let status1 = a.shim.call("read_screen", json!({}));
    assert!(
        status1.text().contains("BELOW FOLD CLICKED") && !status1.text().contains("HEADER CLICKED"),
        "sticky header intercepted click on Below Fold Button:\n{}",
        status1.text()
    );

    // Permanently covered button at top=20px under 120px fixed header -> falls back to DOM click.
    let click_covered = a
        .shim
        .call("press_control", json!({"name": "Always Covered Button"}));
    assert!(!click_covered.is_error(), "{}", click_covered.raw);
    let status2 = a.shim.call("read_screen", json!({}));
    assert!(
        status2.text().contains("ALWAYS COVERED CLICKED")
            && !status2.text().contains("HEADER CLICKED"),
        "sticky header intercepted click on Always Covered Button:\n{}",
        status2.text()
    );
}

// ---------------------------------------------------------------------------
// Issue #232: Native AT-SPI2 fixes (GTK4 Pinta coords & LibreOffice dialogs/text)
// ---------------------------------------------------------------------------

#[test]
fn issue_232_gtk4_pinta_exposes_real_window_coordinates() {
    if !has_dbus_daemon() {
        eprintln!("SKIPPED: dbus-daemon isn't installed");
        return;
    }
    let Some(pinta) = find_program("pinta") else {
        eprintln!("SKIPPED: pinta isn't installed");
        return;
    };
    let mut a = Agent::start();
    let launched = a
        .shim
        .call("launch_app", json!({"app": pinta.to_string_lossy()}));
    assert!(
        !launched.is_error(),
        "launch pinta failed: {}",
        launched.raw
    );

    // Wait up to 10s for GTK4 AT-SPI controls to appear.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last_controls = String::new();
    let mut coords = Vec::new();
    while Instant::now() < deadline {
        let rep = a.shim.call("controls", json!({}));
        if !rep.is_error() {
            last_controls = rep.text();
            coords = parse_coords(&last_controls);
            if coords.len() >= 5 {
                break;
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
    assert!(
        coords.len() >= 5,
        "expected Pinta to expose AT-SPI controls with coordinates, got:\n{last_controls}"
    );

    // Before the fix, GTK4 SCREEN coords returned (0,0,w,h) so every button had center
    // at (w/2, h/2) near the top-left corner (all x < 60, y < 30). With WINDOW coords
    // first, controls span across the real window geometry.
    let max_x = coords.iter().map(|c| c.0).max().unwrap_or(0);
    let max_y = coords.iter().map(|c| c.1).max().unwrap_or(0);
    assert!(
        max_x > 200 || max_y > 200,
        "Pinta controls still look collapsed to bogus (w/2, h/2) coords (max_x={max_x}, max_y={max_y}):\n{last_controls}"
    );
}

#[test]
fn issue_232_libreoffice_writer_reads_document_text_and_prioritizes_dialogs() {
    if !has_dbus_daemon() {
        eprintln!("SKIPPED: dbus-daemon isn't installed");
        return;
    }
    let Some(soffice) = find_program("soffice").or_else(|| find_program("libreoffice")) else {
        eprintln!("SKIPPED: libreoffice/soffice isn't installed");
        return;
    };
    let mut a = Agent::start();

    let marker = "HYPR_WRITER_DOC_MARKER_232";
    let doc_path = a.env.path("issue232.txt");
    fs::write(
        &doc_path,
        format!("{marker}\nSecond line of Writer test.\n"),
    )
    .unwrap();

    let launched = a.shim.call(
        "launch_app",
        json!({
            "app": soffice.to_string_lossy(),
            "args": ["--writer", "--norestore", "--nologo", doc_path.to_string_lossy()]
        }),
    );
    assert!(
        !launched.is_error(),
        "launch libreoffice failed: {}",
        launched.raw
    );

    // 1. Wait for LibreOffice Writer to load and verify read_screen reaches document text
    //    (instead of exhausting MAX_NODES in the unopened menu bar).
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut read_text = String::new();
    while Instant::now() < deadline {
        let rep = a.shim.call("read_screen", json!({}));
        if !rep.is_error() {
            read_text = rep.text();
            if read_text.contains(marker) {
                break;
            }
        }
        thread::sleep(Duration::from_millis(400));
    }
    assert!(
        read_text.contains(marker),
        "LibreOffice Writer read_screen never reached document text {marker:?}:\n{read_text}"
    );

    // 2. Open Find and Replace dialog (ctrl+h) and verify its dialog controls appear in `controls`.
    a.shim.ok("key", json!({"keys": "ctrl+h"}));
    let dialog_deadline = Instant::now() + Duration::from_secs(8);
    let mut dialog_controls = String::new();
    let mut saw_dialog = false;
    while Instant::now() < dialog_deadline {
        let rep = a.shim.call("controls", json!({}));
        if !rep.is_error() {
            dialog_controls = rep.text();
            let lc = dialog_controls.to_lowercase();
            if lc.contains("replace") || lc.contains("find next") || lc.contains("find all") {
                saw_dialog = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(300));
    }
    assert!(
        saw_dialog,
        "LibreOffice Find & Replace dialog controls were buried/missing:\n{dialog_controls}"
    );
    // Dismiss Find & Replace dialog, type a character to dirty the doc, then open
    // the modal Save confirmation dialog (ctrl+q) and verify its buttons are exposed.
    let _ = a.shim.call("key", json!({"keys": "Escape"}));
    thread::sleep(Duration::from_millis(200));
    let _ = a.shim.call("type", json!({"text": " edited"}));
    thread::sleep(Duration::from_millis(200));
    let _ = a.shim.call("key", json!({"keys": "ctrl+q"}));

    let modal_deadline = Instant::now() + Duration::from_secs(6);
    let mut modal_controls = String::new();
    let mut saw_modal = false;
    while Instant::now() < modal_deadline {
        let rep = a.shim.call("controls", json!({}));
        if !rep.is_error() {
            modal_controls = rep.text();
            let lc = modal_controls.to_lowercase();
            if lc.contains("don't save") || (lc.contains("save") && lc.contains("cancel")) {
                saw_modal = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(300));
    }
    assert!(
        saw_modal,
        "LibreOffice modal Save dialog controls were buried/missing:\n{modal_controls}"
    );
    let _ = a.shim.call("key", json!({"keys": "Escape"}));
}

// ---------------------------------------------------------------------------
// Wave 2: Issues #246, #247, #249, #251
// ---------------------------------------------------------------------------

#[test]
fn issue_247_249_controls_past_500_bounds_after_filter_nbsp_and_readonly() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    // Generate 540 leading buttons before our target controls so target controls
    // sit well past both #80 (MAX_CDP_BOUNDS) and #500 (old scan cap).
    let mut filler = String::new();
    for i in 1..=540 {
        filler.push_str(&format!("<button class=\"f\">Item {i}</button>"));
    }
    let html = format!(
        r##"<!doctype html>
<html><head><title>Large Page</title>
<style>.f {{ font-size: 8px; padding: 1px; margin: 0; }}</style>
</head>
<body style="font-family:sans-serif;padding:8px;background:#fff;color:#111">
  <p id="tail-status">Tail Idle</p>
  <p id="nbsp-status">NBSP Idle</p>
  <input id="ro" type="text" readonly aria-label="License Code" value="ABC-999" />
  <input id="rw" type="text" aria-label="Editable Note" value="" />
  <a id="hn-comments" href="#comments" onclick="document.getElementById('nbsp-status').textContent='NBSP Clicked';return false;">174&nbsp;comments</a>
  <div>{filler}</div>
  <button id="tail-btn" style="position:fixed;right:24px;bottom:24px;padding:12px 20px;z-index:10"
    onclick="document.getElementById('tail-status').textContent='Tail Clicked OK'">Unique Tail Button</button>
</body></html>"##
    );
    a.web.page("/large", Page::html(html));
    a.shim.open(&a.web.url("/large"));

    // 1. Back-to-back read_screen + controls(find=...) works cleanly (reuses short-TTL AX snapshot).
    let read = a.shim.call("read_screen", json!({}));
    assert!(
        !read.is_error() && read.text().contains("Tail Idle"),
        "{}",
        read.raw
    );

    // 2. controls(find="Unique Tail Button") finds control past #500 AND includes live @x,y coords
    //    (proving DOM.getContentQuads runs AFTER filtering, not only on the first 80 unfiltered nodes).
    let tail_ctrl = a
        .shim
        .call("controls", json!({"find": "Unique Tail Button"}));
    assert!(
        !tail_ctrl.is_error(),
        "controls(find) past #500 failed: {}",
        tail_ctrl.raw
    );
    let tail_text = tail_ctrl.text();
    let tail_id = find_control_id(&tail_text, "Unique Tail Button")
        .unwrap_or_else(|| panic!("Unique Tail Button missing past #500:\n{tail_text}"));
    assert!(
        tail_id > 500,
        "expected Unique Tail Button to have id > 500, got #{tail_id}:\n{tail_text}"
    );
    let tail_coords = parse_coords(&tail_text);
    assert!(
        !tail_coords.is_empty(),
        "filtered control past #80 is missing @x,y coordinates:\n{tail_text}"
    );

    // 3. press_control(name="Unique Tail Button") finds and clicks control past #500.
    let pressed_tail = a
        .shim
        .call("press_control", json!({"name": "Unique Tail Button"}));
    assert!(
        !pressed_tail.is_error(),
        "press_control(name) past #500 failed: {}",
        pressed_tail.raw
    );
    let after_tail = a.shim.call("read_screen", json!({}));
    assert!(
        after_tail.text().contains("Tail Clicked OK"),
        "Unique Tail Button click did not fire:\n{}",
        after_tail.text()
    );

    // 4. NBSP (\u{a0}) in link text is normalized to regular space and matched by press_control(name=...).
    let nbsp_ctrl = a.shim.call("controls", json!({"find": "174 comments"}));
    assert!(
        !nbsp_ctrl.is_error()
            && nbsp_ctrl.text().contains("174 comments")
            && !nbsp_ctrl.text().contains('\u{a0}'),
        "NBSP was not normalized cleanly in controls:\n{}",
        nbsp_ctrl.text()
    );
    let press_nbsp = a
        .shim
        .call("press_control", json!({"name": "174 comments"}));
    assert!(
        !press_nbsp.is_error(),
        "press_control failed to match NBSP label with normal space: {}",
        press_nbsp.raw
    );
    let after_nbsp = a.shim.call("read_screen", json!({}));
    assert!(
        after_nbsp.text().contains("NBSP Clicked"),
        "NBSP link click did not fire:\n{}",
        after_nbsp.text()
    );

    // 5. <input readonly> is NOT marked [editable], whereas normal <input> IS [editable].
    let ro_ctrl = a.shim.call("controls", json!({"find": "License Code"}));
    assert!(
        !ro_ctrl.is_error() && ro_ctrl.text().contains("License Code"),
        "readonly input missing from controls:\n{}",
        ro_ctrl.text()
    );
    assert!(
        !ro_ctrl.text().contains("editable"),
        "<input readonly> was falsely marked [editable]:\n{}",
        ro_ctrl.text()
    );
    let rw_ctrl = a.shim.call("controls", json!({"find": "Editable Note"}));
    assert!(
        !rw_ctrl.is_error() && rw_ctrl.text().contains("editable"),
        "normal <input> should be marked [editable]:\n{}",
        rw_ctrl.text()
    );
}

#[test]
fn issue_247_js_download_redirect_returns_fast() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page("/warm", Page::solid("Warm", ORANGE, ""));
    a.web.page(
        "/redirect-download",
        Page::html(
            r#"<!doctype html>
<html><head><title>Redirecting</title></head>
<body><script>location.replace('/download');</script></body></html>"#,
        ),
    );
    a.web.page(
        "/download",
        Page::html("downloaded-bytes")
            .header("Content-Type: application/octet-stream")
            .header("Content-Disposition: attachment; filename=\"report.txt\""),
    );

    // Warm up browser first.
    a.shim.open(&a.web.url("/warm"));

    let t0 = Instant::now();
    let reply = a.shim.call(
        "open_url",
        json!({"url": a.web.url("/redirect-download"), "screenshot": false}),
    );
    let elapsed = t0.elapsed();
    assert!(!reply.is_error(), "open_url failed: {}", reply.raw);
    assert!(
        elapsed < Duration::from_secs(4),
        "open_url stalled on JS download redirect ({elapsed:?}): {}",
        reply.text()
    );
}

#[test]
fn issue_247_crashed_renderer_returns_fast_and_recovers_on_open_url() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/healthy",
        Page::html(
            r#"<!doctype html>
<html><head><title>Healthy</title></head>
<body style="font-family:sans-serif;padding:24px">
  <h1>Healthy Page</h1>
  <button>Healthy Button</button>
</body></html>"#,
        ),
    );
    a.web.page(
        "/recovered",
        Page::html(
            r#"<!doctype html>
<html><head><title>Recovered</title></head>
<body style="font-family:sans-serif;padding:24px">
  <h1>Recovered After Crash</h1>
</body></html>"#,
        ),
    );

    a.shim.open(&a.web.url("/healthy"));

    // Crash the tab's renderer process (simulating Aw, Snap!).
    let renderers: Vec<u32> = spec26::procs::browser_procs(a.browser.mark(), &a.browser.launches())
        .into_iter()
        .map(|p| p.pid)
        .filter(|pid| spec26::procs::cmdline(*pid).contains("--type=renderer"))
        .collect();
    assert!(!renderers.is_empty(), "found no renderer process to crash");
    for pid in renderers {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
    }
    thread::sleep(Duration::from_millis(300));

    for (tool, args) in [
        ("controls", json!({})),
        ("read_screen", json!({})),
        ("press_control", json!({"name": "Healthy Button"})),
    ] {
        let start = Instant::now();
        let reply = a.shim.call(tool, args);
        let took = start.elapsed();
        assert!(
            took < Duration::from_millis(1500),
            "{tool} stalled on crashed renderer ({took:?}): {}",
            reply.text()
        );
        assert!(
            reply.is_error(),
            "{tool} should report crashed tab as an error: {}",
            reply.raw
        );
        let msg = reply.text().to_lowercase();
        assert!(
            msg.contains("crashed") || msg.contains("aw, snap"),
            "{tool} gave unclear message for crashed tab: {}",
            reply.text()
        );
    }

    // Navigating with open_url recovers the crashed tab cleanly.
    a.shim.open(&a.web.url("/recovered"));
    let read_recovered = a.shim.call("read_screen", json!({}));
    assert!(
        !read_recovered.is_error() && read_recovered.text().contains("Recovered After Crash"),
        "tab did not recover cleanly after open_url: {}",
        read_recovered.text()
    );
}
