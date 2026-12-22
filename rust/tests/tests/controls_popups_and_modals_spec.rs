//! End-to-end black-box specs for controls, popups, modals, and app splash settle:
//! - Issue #255: Native `<select>` commits `change` & closes popup cleanly without swallowing next click
//! - Issue #257: `<input type="color">` exposed & `<input type="date">` preserves parent `<label>` with clean names
//! - Issue #258: `role="dialog" aria-modal="true"` hides/filters occluded background controls
//! - Issue #260: `<input type="range">` exposes value/min/max & supports `press_control(text=...)`; `read_screen` deduplicates repeated link/button text
//! - Issue #250: LibreOffice splash screen settle (`launch_app("libreoffice", args=["--writer"])`)
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

use std::path::PathBuf;
use std::process::Command;

use serde_json::json;
use spec26::Agent;
use spec26::web::Page;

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
// Issue #255: Native <select> commits change & closes popup cleanly
// ---------------------------------------------------------------------------

#[test]
fn issue_255_native_select_commits_change_and_closes_popup_cleanly() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/select-popup",
        Page::html(
            r#"<!doctype html>
<html><head><title>Select Popup</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <div id="status">SELECTED:gpt-5 CHANGES:0 PROMPT:</div>
  <div style="display:flex;flex-direction:column;gap:6px;width:300px;margin-top:16px">
    <label for="model">Model</label>
    <select id="model" style="height:36px;font-size:16px">
      <option value="gpt-5">gpt-5</option>
      <option value="gemini-2.5-pro">gemini-2.5-pro</option>
      <option value="llama-4">llama-4</option>
    </select>
    <label for="prompt">System Prompt</label>
    <input id="prompt" type="text" style="height:36px;font-size:16px" />
  </div>
  <script>
    let changes = 0;
    const model = document.getElementById('model');
    const promptEl = document.getElementById('prompt');
    const status = document.getElementById('status');
    const render = () => {
      status.textContent = `SELECTED:${model.value} CHANGES:${changes} PROMPT:${promptEl.value}`;
    };
    model.addEventListener('change', () => {
      changes += 1;
      render();
    });
    promptEl.addEventListener('input', render);
    render();
  </script>
</body></html>"#,
        ),
    );

    a.shim.open(&a.web.url("/select-popup"));

    // Test A: Fill <select> via press_control(name, text) WITHOUT enter: true.
    let select_reply = a.shim.call(
        "press_control",
        json!({"name": "Model", "text": "gemini-2.5-pro"}),
    );
    assert!(
        !select_reply.is_error(),
        "press_control on <select> Model failed: {}",
        select_reply.raw
    );
    let after_select = a.shim.call("read_screen", json!({}));
    assert!(!after_select.is_error(), "{}", after_select.raw);
    assert!(
        after_select.text().contains("SELECTED:gemini-2.5-pro")
            && after_select.text().contains("CHANGES:1"),
        "<select> did not commit value and fire change event:\n{}",
        after_select.text()
    );

    // Immediately interact with the input directly beneath <select> WITHOUT sending Escape.
    let prompt_reply = a.shim.call(
        "press_control",
        json!({"name": "System Prompt", "text": "hello world"}),
    );
    assert!(
        !prompt_reply.is_error(),
        "press_control on System Prompt right after <select> failed: {}",
        prompt_reply.raw
    );
    let after_prompt = a.shim.call("read_screen", json!({}));
    assert!(!after_prompt.is_error(), "{}", after_prompt.raw);
    assert!(
        after_prompt.text().contains("PROMPT:hello world")
            && after_prompt.text().contains("SELECTED:gemini-2.5-pro"),
        "next click/fill after <select> was swallowed or reverted selection:\n{}",
        after_prompt.text()
    );

    // Test B: Select an <option> / list item directly by name.
    let option_reply = a.shim.call("press_control", json!({"name": "llama-4"}));
    assert!(
        !option_reply.is_error(),
        "press_control on <option> llama-4 failed: {}",
        option_reply.raw
    );
    let after_option = a.shim.call("read_screen", json!({}));
    assert!(!after_option.is_error(), "{}", after_option.raw);
    assert!(
        after_option.text().contains("SELECTED:llama-4")
            && after_option.text().contains("CHANGES:2"),
        "pressing <option> llama-4 did not update <select> and increment CHANGES:\n{}",
        after_option.text()
    );
}

// ---------------------------------------------------------------------------
// Issue #257: <input type="color"> exposed & <input type="date"> clean labels
// ---------------------------------------------------------------------------

#[test]
fn issue_257_color_input_exposed_and_date_input_preserves_parent_label() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/color-date",
        Page::html(
            r##"<!doctype html>
<html><head><title>Color and Date Inputs</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <div style="display:flex;flex-direction:column;gap:16px;width:320px">
    <div>
      <label for="accent">Accent Color</label>
      <input id="accent" type="color" value="#3b82f6" />
    </div>
    <div>
      <label for="due">Due Date</label>
      <input id="due" type="date" value="2026-12-18" />
    </div>
    <div>
      <label for="start">Start Date</label>
      <input id="start" type="date" value="2026-12-01" />
    </div>
  </div>
</body></html>"##,
        ),
    );

    a.shim.open(&a.web.url("/color-date"));

    let all = a.shim.call("controls", json!({}));
    assert!(!all.is_error(), "controls failed: {}", all.raw);
    let all_text = all.text();

    // 1. <input type="color"> must appear with "Accent Color" and @x,y coordinates.
    let accent_line = all_text
        .lines()
        .find(|line| line.contains("Accent Color"))
        .unwrap_or_else(|| {
            panic!("<input type=\"color\"> ('Accent Color') missing from controls():\n{all_text}")
        });
    assert!(
        !parse_coords(accent_line).is_empty(),
        "<input type=\"color\"> line is missing @x,y coordinates: {accent_line}"
    );

    // 2. Date spinbuttons must not have duplicated tokens like "Month Month" / "Day Day" / "Year Year".
    let all_lc = all_text.to_lowercase();
    for dup in ["month month", "day day", "year year"] {
        assert!(
            !all_lc.contains(dup),
            "date input spinbutton has duplicated name {dup:?}:\n{all_text}"
        );
    }

    // 3. controls(find="Due Date") must find the Due Date control(s) and distinguish them from Start Date.
    let due = a.shim.call("controls", json!({"find": "Due Date"}));
    assert!(
        !due.is_error(),
        "controls(find=Due Date) failed: {}",
        due.raw
    );
    let due_text = due.text();
    assert!(
        !due_text.contains("No matching accessibility controls found")
            && due_text.contains("Due Date"),
        "controls(find=\"Due Date\") did not find Due Date control(s):\n{due_text}\nAll controls:\n{all_text}"
    );
    assert!(
        !due_text.contains("Start Date"),
        "controls(find=\"Due Date\") leaked Start Date controls:\n{due_text}"
    );

    let start = a.shim.call("controls", json!({"find": "Start Date"}));
    assert!(
        !start.is_error(),
        "controls(find=Start Date) failed: {}",
        start.raw
    );
    let start_text = start.text();
    assert!(
        !start_text.contains("No matching accessibility controls found")
            && start_text.contains("Start Date")
            && !start_text.contains("Due Date"),
        "controls(find=\"Start Date\") did not cleanly distinguish Start Date from Due Date:\n{start_text}"
    );
}

// ---------------------------------------------------------------------------
// Issue #258: role="dialog" aria-modal="true" filters occluded background
// ---------------------------------------------------------------------------

#[test]
fn issue_258_aria_modal_dialog_filters_occluded_background_controls() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/modal",
        Page::html(
            r#"<!doctype html>
<html><head><title>Modal Dialog</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <p id="bg-status">BG:IDLE</p>
  <button id="bg-btn" onclick="document.getElementById('bg-status').textContent='BG:CLICKED:' + document.getElementById('bg-in').value">Background Action</button>
  <input id="bg-in" type="text" aria-label="Background Input" />

  <div id="modal" role="dialog" aria-modal="true" aria-label="Terms Dialog"
    style="position:fixed;inset:0;background:rgba(0,0,0,0.6);display:flex;align-items:center;justify-content:center;z-index:100">
    <div style="background:#fff;padding:24px;border-radius:8px">
      <p>Please accept the terms to continue.</p>
      <button id="accept" onclick="document.getElementById('modal').remove()">Accept Terms</button>
    </div>
  </div>
</body></html>"#,
        ),
    );

    a.shim.open(&a.web.url("/modal"));

    // While modal is open: Accept Terms is listed; occluded background controls are filtered out.
    let while_open = a.shim.call("controls", json!({}));
    assert!(!while_open.is_error(), "{}", while_open.raw);
    let open_text = while_open.text();
    assert!(
        open_text.contains("Accept Terms"),
        "modal button 'Accept Terms' missing from controls():\n{open_text}"
    );
    assert!(
        !open_text.contains("Background Action") && !open_text.contains("Background Input"),
        "background controls occluded by aria-modal dialog should be filtered out:\n{open_text}"
    );

    // Dismiss the modal via Accept Terms.
    let dismiss = a
        .shim
        .call("press_control", json!({"name": "Accept Terms"}));
    assert!(
        !dismiss.is_error(),
        "press_control('Accept Terms') failed: {}",
        dismiss.raw
    );

    // Once modal is closed, background controls are exposed and clickable.
    let after_close = a.shim.call("controls", json!({}));
    assert!(!after_close.is_error(), "{}", after_close.raw);
    let close_text = after_close.text();
    assert!(
        close_text.contains("Background Action") && close_text.contains("Background Input"),
        "background controls should reappear after closing modal:\n{close_text}"
    );
    assert!(
        !close_text.contains("Accept Terms"),
        "removed modal button 'Accept Terms' should no longer appear:\n{close_text}"
    );

    let fill_bg = a.shim.call(
        "press_control",
        json!({"name": "Background Input", "text": "unlocked"}),
    );
    assert!(
        !fill_bg.is_error(),
        "fill background input failed: {}",
        fill_bg.raw
    );
    let click_bg = a
        .shim
        .call("press_control", json!({"name": "Background Action"}));
    assert!(
        !click_bg.is_error(),
        "click background button failed: {}",
        click_bg.raw
    );
    let status = a.shim.call("read_screen", json!({}));
    assert!(
        !status.is_error() && status.text().contains("BG:CLICKED:unlocked"),
        "background controls were not clickable after dismissing modal:\n{}",
        status.text()
    );
}

// ---------------------------------------------------------------------------
// Issue #260: <input type="range"> value/fill & read_screen deduplication
// ---------------------------------------------------------------------------

#[test]
fn issue_260_range_slider_value_fill_and_read_screen_dedup() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/slider-and-dedup",
        Page::html(
            r##"<!doctype html>
<html><head><title>Slider and Dedup</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <div id="temp-out">TEMP:0.7</div>
  <label for="temp">Temperature</label>
  <input id="temp" type="range" min="0" max="2" step="0.1" value="0.7"
    oninput="document.getElementById('temp-out').textContent='TEMP:'+this.value"
    onchange="document.getElementById('temp-out').textContent='TEMP:'+this.value" />
  <p><a href="#spec" aria-label="W3C specifications (external)">W3C specifications <span>(external)</span></a></p>
  <p><button aria-label="Bold"><b>B</b> Bold</button></p>
</body></html>"##,
        ),
    );

    a.shim.open(&a.web.url("/slider-and-dedup"));

    // 1. controls(find="Temperature") exposes current slider value (0.7).
    let slider_ctrl = a.shim.call("controls", json!({"find": "Temperature"}));
    assert!(
        !slider_ctrl.is_error(),
        "controls(find=Temperature) failed: {}",
        slider_ctrl.raw
    );
    let slider_text = slider_ctrl.text();
    let slider_line = slider_text
        .lines()
        .find(|line| line.contains("Temperature"))
        .unwrap_or_else(|| panic!("Temperature slider missing from controls():\n{slider_text}"));
    assert!(
        slider_line.contains("0.7"),
        "slider line should expose current value '0.7': {slider_line}"
    );

    // 2. press_control(name="Temperature", text="1.4") updates the slider and DOM readout.
    let set_slider = a.shim.call(
        "press_control",
        json!({"name": "Temperature", "text": "1.4"}),
    );
    assert!(
        !set_slider.is_error(),
        "press_control(name=Temperature, text=1.4) failed: {}",
        set_slider.raw
    );

    let read = a.shim.call("read_screen", json!({}));
    assert!(!read.is_error(), "read_screen failed: {}", read.raw);
    let read_text = read.text();
    assert!(
        read_text.contains("TEMP:1.4"),
        "slider update did not reflect TEMP:1.4 in DOM:\n{read_text}"
    );

    // 3. read_screen deduplicates repeated link/button text.
    let lines: Vec<&str> = read_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    assert!(
        lines.contains(&"W3C specifications (external)"),
        "expected link text 'W3C specifications (external)' in read_screen:\n{read_text}"
    );
    assert!(
        !lines
            .windows(2)
            .any(|w| w[0] == "W3C specifications (external)"
                && w[1].starts_with("W3C specifications")),
        "read_screen emitted duplicated consecutive lines for link:\n{read_text}"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("W3C specifications"))
            .count(),
        1,
        "read_screen should emit 'W3C specifications' once, not duplicated:\n{read_text}"
    );
    assert_eq!(
        lines.iter().filter(|line| **line == "Bold").count(),
        1,
        "read_screen should emit button 'Bold' once without duplicating its label:\n{read_text}"
    );
}

// ---------------------------------------------------------------------------
// Issue #250: LibreOffice splash screen settle
// ---------------------------------------------------------------------------

#[test]
fn issue_250_libreoffice_launch_app_settles_past_splash_screen() {
    if !has_dbus_daemon() {
        eprintln!("SKIPPED: dbus-daemon isn't installed");
        return;
    }
    let Some(libreoffice) = find_program("libreoffice") else {
        eprintln!("SKIPPED: libreoffice isn't installed");
        return;
    };

    let mut a = Agent::start();
    let before = a.shim.screenshot();

    // Launch LibreOffice Writer WITHOUT --nologo so the splash screen runs.
    let launched = a.shim.call(
        "launch_app",
        json!({
            "app": libreoffice.to_string_lossy(),
            "args": ["--writer"]
        }),
    );
    assert!(
        !launched.is_error(),
        "launch_app(libreoffice --writer) failed: {}",
        launched.raw
    );
    assert!(
        launched.text().contains("its window is on your screen"),
        "expected launch_app to report a mapped window, got: {}",
        launched.text()
    );

    // Immediately inspect screenshot() and controls() with NO polling loop:
    // the main Writer window (not the small splash screen) must already be mapped and ready.
    let after = a.shim.screenshot();
    let changed = after.changed_pixels(&before);
    let total = (after.width * after.height) as usize;
    assert!(
        changed > total / 2,
        "immediate screenshot after launch_app(libreoffice --writer) looks like a small splash screen rather than the full Writer window ({changed} changed pixels out of {total})"
    );

    let ctrl = a.shim.call("controls", json!({}));
    assert!(
        !ctrl.is_error(),
        "immediate controls() failed: {}",
        ctrl.raw
    );
    let ctrl_text = ctrl.text();
    let coords = parse_coords(&ctrl_text);
    let max_x = coords.iter().map(|c| c.0).max().unwrap_or(0);
    let lc = ctrl_text.to_lowercase();
    let has_writer_ui =
        lc.contains("file") || lc.contains("edit") || lc.contains("save") || lc.contains("bold");
    assert!(
        coords.len() >= 5 && max_x > 400 && has_writer_ui,
        "launch_app returned before LibreOffice Writer's main window was ready (likely still on splash screen); immediate controls():\n{ctrl_text}"
    );
}
