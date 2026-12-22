//! Black-box tests for #256:
//! 1. Continuous 60fps canvas / CSS animations do not incur the full ~1,000 ms
//!    settle-timeout cap on standalone `click`/`key` calls or inside `batch`.
//! 2. Optional `hold_ms` parameter on `key` (standalone and inside `batch`)
//!    holds the key down for the requested duration and rejects invalid values.
//! 3. Non-animating static UI responses (e.g. a 60 ms `setTimeout` update)
//!    still settle cleanly before returning.
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

#[path = "."]
mod probe_host {
    pub(crate) use super::spec26::{TIMEOUT, wait_until};

    #[path = "../spec25/probe.rs"]
    #[allow(dead_code)]
    pub mod probe;
}

use std::path::PathBuf;
use std::time::{Duration, Instant};

use probe_host::probe::{Probe, non_modifier_presses};
use serde_json::{Value, json};
use spec26::web::Page;
use spec26::{Agent, Daemon, Env, GREEN, HEIGHT, Image, MAGENTA, RED, Shim, WIDTH, centre, css};

fn screen_socket(env: &Env, session: u64) -> PathBuf {
    env.runtime_dir()
        .join("hypr-computer")
        .join(format!("screen-{session}"))
        .join("wayland")
}

/// HTML page with a continuous 60fps `requestAnimationFrame` canvas animation
/// that counts canvas clicks and window keydowns in DOM text.
fn animated_canvas_page() -> Page {
    Page::html(
        r#"<!doctype html>
<html><head><title>60fps Animated Canvas</title></head>
<body style="margin:0;overflow:hidden;background:#111">
<canvas id="c" width="1280" height="800" style="position:fixed;inset:0;width:100vw;height:100vh;display:block"></canvas>
<div id="status" style="position:fixed;top:8px;left:8px;pointer-events:none;font:14px monospace;color:#fff;background:rgba(0,0,0,0.65);padding:4px 8px">BOOT</div>
<script>
const c = document.getElementById('c');
const ctx = c.getContext('2d');
const status = document.getElementById('status');
let frame = 0;
let clicks = 0;
const keys = [];
let ready = false;

function renderStatus() {
  status.textContent = (ready ? 'READY ' : 'BOOT ') + 'CLICKS:' + clicks + ' KEYS:' + JSON.stringify(keys);
}

c.addEventListener('click', () => {
  clicks += 1;
  renderStatus();
});

window.addEventListener('keydown', (e) => {
  if (e.key === ' ' || e.key.startsWith('Arrow')) {
    e.preventDefault();
  }
  keys.push(e.key);
  renderStatus();
});

function tick() {
  frame += 1;
  const x = (frame * 7) % (c.width - 120);
  const y = 120 + Math.round(Math.sin(frame / 10) * 80);
  ctx.fillStyle = '#182230';
  ctx.fillRect(0, 0, c.width, c.height);
  ctx.fillStyle = 'hsl(' + ((frame * 5) % 360) + ', 85%, 55%)';
  ctx.fillRect(x, y, 120, 120);
  ctx.fillStyle = '#fff';
  ctx.font = '24px monospace';
  ctx.fillText('F=' + frame, 24, 90);
  if (!ready && frame >= 5) {
    ready = true;
    renderStatus();
  }
  requestAnimationFrame(tick);
}
requestAnimationFrame(tick);
</script>
</body></html>"#,
    )
}

/// Polls `read_screen` until `needle` appears, or fails with the last text read.
fn wait_for_screen_text(shim: &mut Shim, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last = String::new();
    while Instant::now() < deadline {
        let reply = shim.ok("read_screen", json!({}));
        last = reply.text();
        if last.contains(needle) {
            return last;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {needle:?} in read_screen; last output:\n{last}");
}

/// 4 sequential standalone clicks on a continuous 60fps `requestAnimationFrame`
/// canvas must all land and complete well under `4 * 1000 ms` (early animation
/// detection instead of burning the 1 s settle cap on every click).
#[test]
fn sixty_fps_canvas_clicks_do_not_hit_settle_cap() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page("/anim-clicks", animated_canvas_page());
    a.shim.open(&a.web.url("/anim-clicks"));
    wait_for_screen_text(&mut a.shim, "READY");

    let coords = [(320, 440), (440, 440), (560, 440), (680, 440)];
    let started = Instant::now();
    for (x, y) in coords {
        a.shim
            .ok("click", json!({"x": x, "y": y, "screenshot": false}));
    }
    let took = started.elapsed();

    let text = wait_for_screen_text(&mut a.shim, "CLICKS:4");
    assert!(
        text.contains("CLICKS:4"),
        "expected all 4 clicks to reach the animating canvas; got:\n{text}"
    );
    assert!(
        took < Duration::from_millis(1800),
        "4 standalone clicks on a 60fps canvas took {took:?} (limit < 1800 ms) — \
         hitting the ~1000 ms settle cap per click (#256)"
    );
}

/// A 6-step `batch` of `click` + 5 `key` steps on a continuous 60fps
/// `requestAnimationFrame` canvas must record all 6 inputs and finish in
/// under 900 ms (no per-step or final 1 s settle stall).
#[test]
fn sixty_fps_canvas_batch_of_click_and_keys_runs_fast() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page("/anim-batch", animated_canvas_page());
    a.shim.open(&a.web.url("/anim-batch"));
    wait_for_screen_text(&mut a.shim, "READY");

    let started = Instant::now();
    a.shim.ok(
        "batch",
        json!({
            "steps": [
                {"action": "click", "x": 640, "y": 440},
                {"action": "key", "keys": "Right"},
                {"action": "key", "keys": "Right"},
                {"action": "key", "keys": "Space"},
                {"action": "key", "keys": "Left"},
                {"action": "key", "keys": "Space"}
            ],
            "screenshot": false
        }),
    );
    let took = started.elapsed();

    let want_keys = r#"KEYS:["ArrowRight","ArrowRight"," ","ArrowLeft"," "]"#;
    let text = wait_for_screen_text(&mut a.shim, want_keys);
    assert!(
        text.contains("CLICKS:1") && text.contains(want_keys),
        "expected 1 click and all 5 keys in DOM; got:\n{text}"
    );
    assert!(
        took < Duration::from_millis(900),
        "6-step batch on a 60fps canvas took {took:?} (limit < 900 ms) — \
         settle stalled on continuous animation (#256)"
    );
}

/// `tools/list` exposes optional integer `hold_ms` on `key`, and invalid
/// `hold_ms` values are rejected cleanly both standalone and in `batch`
/// before any input is emitted.
#[test]
fn key_hold_ms_schema_and_validation() {
    let env = Env::new();
    let _daemon = Daemon::spawn(&env, env.command(&spec26::bin("hypr-computer-daemon")));
    let mut shim = Shim::start(&env);
    shim.screenshot();
    let probe = Probe::start(&screen_socket(&env, 1));
    assert_eq!((probe.width, probe.height), (WIDTH as i32, HEIGHT as i32));
    probe.wait_keyboard_focus();

    // 1. `tools/list` schema for `key` must expose optional integer `hold_ms`.
    let list = shim.request("tools/list", json!({}));
    let tools = list["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools/list failed: {list}"));
    let key_tool = tools
        .iter()
        .find(|t| t["name"] == "key")
        .unwrap_or_else(|| panic!("no `key` tool in tools/list: {list}"));
    let schema = &key_tool["inputSchema"];
    let hold_prop = &schema["properties"]["hold_ms"];
    assert_eq!(
        hold_prop["type"],
        json!("integer"),
        "`key` inputSchema must expose integer `hold_ms`: {schema}"
    );
    assert!(
        !schema["required"]
            .as_array()
            .is_some_and(|r| r.contains(&json!("hold_ms"))),
        "`hold_ms` must be optional (not in `required`): {schema}"
    );

    // 2. Invalid `hold_ms` values on standalone `key` are rejected without pressing anything.
    for bad in [json!(-5), json!(999_999), json!("180"), json!(12.5)] {
        let mark = probe.mark();
        let reply = shim.call("key", json!({"keys": "Right", "hold_ms": bad}));
        assert!(
            reply.is_error(),
            "expected invalid hold_ms {bad} to fail; got: {}",
            reply.raw
        );
        let events = probe.settle(mark);
        assert!(
            non_modifier_presses(&events).is_empty(),
            "invalid hold_ms {bad} must not press any key: {events:?}"
        );
    }

    // 3. Invalid `hold_ms` inside a `batch` step fails validation before step 1 runs.
    for bad in [json!(-5), json!(999_999)] {
        let mark = probe.mark();
        let reply = shim.call(
            "batch",
            json!({
                "steps": [
                    {"action": "key", "keys": "a"},
                    {"action": "key", "keys": "Space", "hold_ms": bad}
                ],
                "screenshot": false
            }),
        );
        assert!(
            reply.is_error(),
            "expected batch with invalid hold_ms {bad} to fail; got: {}",
            reply.raw
        );
        let events = probe.settle(mark);
        assert!(
            non_modifier_presses(&events).is_empty(),
            "batch with invalid hold_ms {bad} must not run earlier steps: {events:?}"
        );
    }
}

/// `key` with `hold_ms` holds the key down for the requested duration in real
/// Chromium, both as a standalone `key` call and inside a `batch` step.
#[test]
fn key_hold_ms_holds_key_down_for_requested_duration_standalone_and_in_batch() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/hold",
        Page::html(
            r#"<!doctype html>
<html><head><title>Key Hold Timer</title></head>
<body style="margin:0;height:100vh;background:#222;color:#fff;font:16px monospace;padding:20px">
<div id="out">HOLDS:[]</div>
<script>
const out = document.getElementById('out');
const downAt = Object.create(null);
const holds = [];

window.addEventListener('keydown', (e) => {
  if (e.key === ' ' || e.key.startsWith('Arrow')) {
    e.preventDefault();
  }
  if (e.repeat) return;
  if (downAt[e.key] === undefined) {
    downAt[e.key] = performance.now();
  }
});

window.addEventListener('keyup', (e) => {
  if (downAt[e.key] === undefined) return;
  const ms = Math.round(performance.now() - downAt[e.key]);
  delete downAt[e.key];
  const label = e.key === ' ' ? 'Space' : e.key;
  holds.push({ key: label, ms });
  out.textContent = 'HOLDS:' + JSON.stringify(holds);
});
</script>
</body></html>"#,
        ),
    );

    a.shim.open(&a.web.url("/hold"));
    wait_for_screen_text(&mut a.shim, "HOLDS:[]");

    // Focus the page body before sending key holds.
    a.shim
        .ok("click", json!({"x": 640, "y": 440, "screenshot": false}));

    // 1. Standalone `key` with `hold_ms: 180` on `Right` ("ArrowRight").
    a.shim.ok(
        "key",
        json!({"keys": "Right", "hold_ms": 180, "screenshot": false}),
    );

    let text1 = wait_for_screen_text(&mut a.shim, "ArrowRight");
    let holds1 = parse_holds(&text1);
    let right_ms = holds1
        .iter()
        .find(|(k, _)| k == "ArrowRight")
        .map(|(_, ms)| *ms)
        .unwrap_or_else(|| panic!("no ArrowRight hold recorded: {holds1:?}"));
    assert!(
        right_ms >= 130,
        "expected standalone `key` hold_ms=180 to keep ArrowRight held >= 130 ms, \
         got {right_ms} ms (all holds: {holds1:?})"
    );

    // 2. `key` with `hold_ms: 150` inside a `batch` step on `Space` (" ").
    a.shim.ok(
        "batch",
        json!({
            "steps": [
                {"action": "key", "keys": "Space", "hold_ms": 150}
            ],
            "screenshot": false
        }),
    );

    let text2 = wait_for_screen_text(&mut a.shim, "Space");
    let holds2 = parse_holds(&text2);
    let space_ms = holds2
        .iter()
        .find(|(k, _)| k == "Space")
        .map(|(_, ms)| *ms)
        .unwrap_or_else(|| panic!("no Space hold recorded: {holds2:?}"));
    assert!(
        space_ms >= 100,
        "expected batched `key` hold_ms=150 to keep Space held >= 100 ms, \
         got {space_ms} ms (all holds: {holds2:?})"
    );
}

fn parse_holds(screen_text: &str) -> Vec<(String, i64)> {
    let line = screen_text
        .lines()
        .find(|l| l.contains("HOLDS:"))
        .unwrap_or_else(|| panic!("no HOLDS: line in read_screen:\n{screen_text}"));
    let raw = line.split_once("HOLDS:").unwrap().1.trim();
    let arr: Vec<Value> =
        serde_json::from_str(raw).unwrap_or_else(|e| panic!("bad HOLDS json ({e}): {raw}"));
    arr.into_iter()
        .map(|entry| {
            let key = entry["key"].as_str().unwrap_or_default().to_owned();
            let ms = entry["ms"].as_i64().unwrap_or(-1);
            (key, ms)
        })
        .collect()
}

/// Non-regression check: on a static (non-animating) page where clicking a
/// button updates DOM text and background after a 60 ms `setTimeout`,
/// `click` with `screenshot: true` still waits for the single-shot UI update
/// before returning.
#[test]
fn static_ui_delayed_update_still_settles_cleanly() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    let bg_before = css(RED);
    let bg_after = css(GREEN);
    let btn_color = css(MAGENTA);
    a.web.page(
        "/static-delay",
        Page::html(format!(
            r#"<!doctype html>
<html><head><title>Static Delayed UI</title></head>
<body style="margin:0;height:100vh;background:{bg_before};padding:48px;box-sizing:border-box;font-family:sans-serif">
  <p id="status" style="color:#fff;font-size:24px;margin:0 0 24px 0">STATUS:INITIAL</p>
  <div id="trigger" role="button" style="width:260px;height:100px;background:{btn_color};color:#000;user-select:none;outline:none;font-size:24px;display:flex;align-items:center;justify-content:center">Apply Update</div>
  <script>
    document.getElementById('trigger').addEventListener('click', () => {{
      setTimeout(() => {{
        document.getElementById('status').textContent = 'STATUS:UPDATED';
        document.body.style.background = '{bg_after}';
      }}, 60);
    }});
  </script>
</body></html>"#
        )),
    );

    a.shim.open(&a.web.url("/static-delay"));
    wait_for_screen_text(&mut a.shim, "STATUS:INITIAL");

    let before = a.shim.screenshot();
    assert!(
        before.shows(RED),
        "expected initial red page before click: {before:?}"
    );
    let btn_box = before
        .bbox(MAGENTA)
        .expect("couldn't locate magenta button on static page");
    let (bx, by) = centre(btn_box);

    // Pre-position the pointer over the button so clicking does not trigger a
    // separate pointer-enter / cursor commit ahead of the 60 ms setTimeout.
    a.shim.ok("move", json!({"x": bx, "y": by}));

    let reply = a
        .shim
        .ok("click", json!({"x": bx, "y": by, "screenshot": true}));
    let after = Image::from_result(&reply.raw["result"]);
    assert!(
        after.shows(GREEN),
        "click screenshot returned before 60 ms setTimeout UI update settled: {after:?}"
    );

    let text = a.shim.ok("read_screen", json!({})).text();
    assert!(
        text.contains("STATUS:UPDATED"),
        "expected STATUS:UPDATED immediately after settled click; got:\n{text}"
    );
}
