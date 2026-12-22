//! Regression tests for #233:
//! 1. Multi-point `drag(points)` preserves curves on Chromium canvas and GTK4 (Pinta)
//!    instead of collapsing waypoints inside a single frame window.
//! 2. First `drag` on a freshly opened window positions the pointer before pressing,
//!    preventing a stray stroke from the canvas corner `(0, 0)` on GTK4/Pinta.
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

use probe_host::probe::{BTN_LEFT, Event, Probe};
use serde_json::json;
use spec26::web::Page;
use spec26::{Agent, Daemon, Env, HEIGHT, Image, Shim, WIDTH};

fn px(v: f64) -> i64 {
    v.floor() as i64
}

fn installed(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|d| d.join(program).is_file()))
        .unwrap_or(false)
}

fn screen_socket(env: &Env, session: u64) -> PathBuf {
    env.runtime_dir()
        .join("hypr-computer")
        .join(format!("screen-{session}"))
        .join("wayland")
}

/// Multi-point drag delivers every waypoint in order to the Wayland probe.
#[test]
fn probe_multipoint_drag_delivers_all_waypoints_in_order() {
    let env = Env::new();
    let _daemon = Daemon::spawn(&env, env.command(&spec26::bin("hypr-computer-daemon")));
    let mut shim = Shim::start(&env);
    shim.screenshot();
    let probe = Probe::start(&screen_socket(&env, 1));
    assert_eq!((probe.width, probe.height), (WIDTH as i32, HEIGHT as i32));

    let waypoints: Vec<(i64, i64)> = (0..15)
        .map(|i| {
            let x = 160 + i * 60;
            let y = if i % 2 == 0 { 220 } else { 420 };
            (x, y)
        })
        .collect();
    let pts: Vec<_> = waypoints.iter().map(|&(x, y)| json!([x, y])).collect();

    let mark = probe.mark();
    shim.ok("drag", json!({"points": pts}));
    probe.wait_for(mark, |e| {
        e.iter()
            .any(|e| matches!(e, Event::Button { pressed: false, .. }))
    });
    let events = probe.settle(mark);

    let buttons: Vec<(usize, u32, bool, i64, i64)> = events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| match e {
            Event::Button {
                button,
                pressed,
                x,
                y,
                ..
            } => Some((i, *button, *pressed, px(*x), px(*y))),
            _ => None,
        })
        .collect();
    assert_eq!(buttons.len(), 2, "one press and one release: {events:?}");
    let (press, release) = (buttons[0], buttons[1]);
    assert_eq!(
        (press.1, press.2, press.3, press.4),
        (BTN_LEFT, true, waypoints[0].0, waypoints[0].1)
    );
    let last = *waypoints.last().unwrap();
    assert_eq!(
        (release.1, release.2, release.3, release.4),
        (BTN_LEFT, false, last.0, last.1)
    );

    let held: Vec<(i64, i64)> = events[press.0..release.0]
        .iter()
        .filter_map(|e| match e {
            Event::Motion { x, y } => Some((px(*x), px(*y))),
            _ => None,
        })
        .collect();
    let mut cursor = 0;
    for &wp in &waypoints[1..] {
        let found = held[cursor..].iter().position(|&p| p == wp);
        assert!(
            found.is_some(),
            "waypoint {wp:?} missing in order from held motions {held:?}"
        );
        cursor += found.unwrap();
    }
}

/// The very first drag on a freshly opened window positions the pointer at the
/// start (emitting PointerEnter at start) BEFORE pressing the left button.
#[test]
fn probe_first_drag_enters_at_start_before_pressing() {
    let env = Env::new();
    let _daemon = Daemon::spawn(&env, env.command(&spec26::bin("hypr-computer-daemon")));
    let mut shim = Shim::start(&env);
    shim.screenshot();
    let probe = Probe::start(&screen_socket(&env, 1));
    assert_eq!((probe.width, probe.height), (WIDTH as i32, HEIGHT as i32));

    let mark = probe.mark();
    shim.ok("drag", json!({"x1": 300, "y1": 250, "x2": 500, "y2": 250}));
    probe.wait_for(mark, |e| {
        e.iter()
            .any(|e| matches!(e, Event::Button { pressed: false, .. }))
    });
    let events = probe.settle(mark);

    let enter_idx = events
        .iter()
        .position(|e| matches!(e, Event::PointerEnter { x, y } if px(*x) == 300 && px(*y) == 250));
    let press_idx = events.iter().position(|e| {
        matches!(
            e,
            Event::Button {
                button: BTN_LEFT,
                pressed: true,
                ..
            }
        )
    });
    let (Some(enter_idx), Some(press_idx)) = (enter_idx, press_idx) else {
        panic!("expected PointerEnter at (300,250) and left press; got {events:?}");
    };
    assert!(
        enter_idx < press_idx,
        "PointerEnter ({enter_idx}) must precede press ({press_idx}): {events:?}"
    );
    // Because Move(first) is sent as its own request before Press(first),
    // the probe also receives a Motion at (300, 250) before Press, proving
    // there was a separate compositor turn / read barrier between Enter and Press.
    let pre_press_motion = events[enter_idx + 1..press_idx]
        .iter()
        .any(|e| matches!(e, Event::Motion { x, y } if px(*x) == 300 && px(*y) == 250));
    assert!(
        pre_press_motion,
        "expected pointer positioned and read before press (separate pre-press turn): {events:?}"
    );
}

/// Multi-point zigzag drag in Chromium HTML canvas delivers the peaks and
/// valleys to `pointermove` listeners instead of coalescing them into one line.
#[test]
fn chromium_canvas_multipoint_zigzag_preserves_peaks_and_valleys() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/canvas",
        Page::html(
            r#"<!doctype html>
<html><head><title>Zigzag Canvas</title></head>
<body style="margin:0;overflow:hidden;background:#fff">
<canvas id="c" width="1280" height="800" style="display:block;width:1280px;height:800px"></canvas>
<div id="out" style="position:fixed;top:0;left:0;font:12px monospace">READY</div>
<script>
const c = document.getElementById('c');
const ctx = c.getContext('2d');
const out = document.getElementById('out');
let down = false;
let pts = [];
c.addEventListener('pointerdown', (e) => {
  down = true;
  pts = [[Math.round(e.clientX), Math.round(e.clientY)]];
  ctx.beginPath();
  ctx.moveTo(e.clientX, e.clientY);
  ctx.lineWidth = 4;
  ctx.strokeStyle = '#d00';
});
c.addEventListener('pointermove', (e) => {
  if (!down) return;
  pts.push([Math.round(e.clientX), Math.round(e.clientY)]);
  ctx.lineTo(e.clientX, e.clientY);
  ctx.stroke();
});
window.addEventListener('pointerup', (e) => {
  if (!down) return;
  down = false;
  pts.push([Math.round(e.clientX), Math.round(e.clientY)]);
  out.textContent = 'PTS:' + JSON.stringify(pts);
});
</script>
</body></html>"#,
        ),
    );

    a.shim.open(&a.web.url("/canvas"));

    // 15-point zigzag oscillating between y=260 (peaks) and y=540 (valleys).
    let waypoints: Vec<(u32, u32)> = (0..15)
        .map(|i| {
            let x = 140 + i * 65;
            let y = if i % 2 == 0 { 260 } else { 540 };
            (x, y)
        })
        .collect();
    let pts_json: Vec<_> = waypoints.iter().map(|&(x, y)| json!([x, y])).collect();

    let started = Instant::now();
    a.shim.ok("drag", json!({"points": pts_json}));
    let took = started.elapsed();

    let read = a.shim.ok("read_screen", json!({}));
    let text = read.text();
    let line = text
        .lines()
        .find(|l| l.contains("PTS:"))
        .unwrap_or_else(|| panic!("no PTS output in read_screen ({took:?}): {text}"));
    let json_part = line.split_once("PTS:").unwrap().1.trim();
    let recorded: Vec<[i64; 2]> = serde_json::from_str(json_part)
        .unwrap_or_else(|e| panic!("bad PTS json ({e}): {json_part}"));

    // Count alternating top and bottom extrema relative to the first peak's viewport Y
    // (Chromium's toolbar offsets clientY relative to screen Y by ~87px, while the
    // peak-to-valley delta remains 280px).
    assert!(
        !recorded.is_empty(),
        "Chromium recorded zero pointer points"
    );
    let top_y = recorded[0][1];
    let bot_y = top_y + 280;
    let mut extrema = Vec::new();
    for &[_, y] in &recorded {
        let band = if y <= top_y + 60 {
            Some('T')
        } else if y >= bot_y - 60 {
            Some('B')
        } else {
            None
        };
        if let Some(b) = band
            && extrema.last() != Some(&b)
        {
            extrema.push(b);
        }
    }
    assert!(
        extrema.len() >= 12,
        "Chromium coalesced zigzag curve! Expected >=12 alternating peaks/valleys from 15-point \
         zigzag, got {} ({extrema:?}) across {} points (took {took:?}): {recorded:?}",
        extrema.len(),
        recorded.len()
    );
    assert!(
        took < Duration::from_secs(5),
        "15-point Chromium zigzag drag was too slow: {took:?}"
    );
}

/// Regression test for #248: HTML5 `draggable="true"` Kanban drop works for
/// both 2-point `drag(x1,y1,x2,y2)` and multi-point `drag(points)` without
/// racing Chromium's async `dragover -> wl_data_offer.accept` IPC before drop.
#[test]
fn chromium_html5_draggable_kanban_fires_drop_for_2pt_and_multipoint_drag() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/kanban",
        Page::html(
            r#"<!doctype html>
<html><head><title>Kanban DnD</title></head>
<body style="margin:0;padding:40px;font-family:sans-serif;background:#f5f5f5;display:flex;gap:80px">
  <div id="todo" style="width:320px;height:420px;background:#e0e7ff;padding:20px;box-sizing:border-box">
    <h2>To Do</h2>
    <div id="card1" draggable="true" style="width:240px;height:80px;background:#ff00ff;color:#000;padding:16px;margin-bottom:20px;cursor:grab;box-sizing:border-box">Card 1</div>
    <div id="card2" draggable="true" style="width:240px;height:80px;background:#ff8000;color:#000;padding:16px;cursor:grab;box-sizing:border-box">Card 2</div>
  </div>
  <div id="done" style="width:320px;height:420px;background:#00ff80;padding:20px;box-sizing:border-box">
    <h2>Done</h2>
  </div>
  <div id="log" style="position:fixed;bottom:8px;left:8px;font:12px monospace">EVENTS:[]</div>
<script>
const events = [];
const logEl = document.getElementById('log');
const done = document.getElementById('done');
function record(ev) {
  events.push(ev);
  logEl.textContent = 'EVENTS:' + JSON.stringify(events);
}
for (const id of ['card1', 'card2']) {
  const el = document.getElementById(id);
  el.addEventListener('dragstart', (e) => {
    e.dataTransfer.setData('text/plain', id);
    e.dataTransfer.effectAllowed = 'move';
    record('dragstart:' + id);
  });
  el.addEventListener('dragend', (e) => {
    record('dragend:' + id + ':' + e.dataTransfer.dropEffect);
  });
}
done.addEventListener('dragenter', (e) => {
  e.preventDefault();
  e.dataTransfer.dropEffect = 'move';
  record('dragenter');
});
done.addEventListener('dragover', (e) => {
  e.preventDefault();
  e.dataTransfer.dropEffect = 'move';
});
done.addEventListener('drop', (e) => {
  e.preventDefault();
  const id = e.dataTransfer.getData('text/plain');
  const card = document.getElementById(id);
  if (card) done.appendChild(card);
  record('drop:' + id);
});
</script>
</body></html>"#,
        ),
    );

    a.shim.open(&a.web.url("/kanban"));

    let shot = a.shim.screenshot();
    let card1_box = shot
        .bbox([0xff, 0x00, 0xff])
        .expect("couldn't locate Card 1 on Kanban page");
    let card2_box = shot
        .bbox([0xff, 0x80, 0x00])
        .expect("couldn't locate Card 2 on Kanban page");
    let done_box = shot
        .bbox([0x00, 0xff, 0x80])
        .expect("couldn't locate Done column on Kanban page");
    let (c1x, c1y) = spec26::centre(card1_box);
    let (c2x, c2y) = spec26::centre(card2_box);
    let (dx, dy) = spec26::centre(done_box);

    // 1. 2-point drag(x1, y1, x2, y2): Card 2 (bottom card) -> Done.
    // Dragging the bottom card first keeps Card 1 at its own coordinates
    // instead of shifting into the exact pixel pressed <400ms earlier.
    a.shim
        .ok("drag", json!({"x1": c2x, "y1": c2y, "x2": dx, "y2": dy}));
    let text1 = a.shim.ok("read_screen", json!({})).text();
    assert!(
        text1.contains("drop:card2") && text1.contains("dragend:card2:move"),
        "2-point drag failed to fire HTML5 drop for card2! Events: {text1}"
    );

    // 2. Multi-point drag(points): Card 1 (top card) -> Done via an arched path.
    let mid_x = (c1x + dx) / 2;
    let mid_y = c1y.min(dy).saturating_sub(40);
    a.shim.ok(
        "drag",
        json!({"points": [[c1x, c1y], [mid_x, mid_y], [dx, dy]]}),
    );
    let text2 = a.shim.ok("read_screen", json!({})).text();
    assert!(
        text2.contains("drop:card1") && text2.contains("dragend:card1:move"),
        "multi-point drag failed to fire HTML5 drop for card1! card1_box={card1_box:?} \
         card2_box={card2_box:?} done_box={done_box:?} Events: {text2}"
    );
}

/// Real GTK4/Pinta verification:
/// 1. First drag right after `launch_app("pinta")` draws no stray line from the canvas top-left corner.
/// 2. A 40-point sine wave preserves its full vertical amplitude (~160px) instead of collapsing.
#[test]
fn pinta_first_stroke_has_no_stray_line_and_sine_wave_keeps_amplitude() {
    if !installed("pinta") {
        eprintln!("SKIPPED: pinta is not installed on this machine");
        return;
    }

    let env = Env::new();
    let _daemon = Daemon::spawn(&env, env.command(&spec26::bin("hypr-computer-daemon")));
    let mut shim = Shim::start(&env);
    shim.screenshot();

    shim.ok("launch_app", json!({"app": "pinta"}));
    // Wait until Pinta finishes laying out its chrome (top toolbar + left sidebar)
    // and its painted canvas stabilizes across two consecutive screenshots.
    let mut prev: Option<Image> = None;
    let (ready, before_first) = shim.screenshot_until(Duration::from_secs(10), |img| {
        let ok = find_white_canvas(img)
            .is_some_and(|(l, t, r, b)| l >= 80 && t >= 60 && r - l >= 300 && b - t >= 250);
        let settled = ok && prev.as_ref().is_some_and(|p| p == img);
        prev = Some(img.clone());
        settled
    });
    assert!(ready, "Pinta never finished painting its canvas and chrome");
    let canvas = find_white_canvas(&before_first)
        .unwrap_or_else(|| panic!("couldn't locate white canvas in Pinta screenshot"));
    let (cl, ct, cr, cb) = canvas;

    // 1. VERY FIRST drag on Pinta: short horizontal stroke well inside canvas (away from corner).
    let stroke_x1 = cl + 120;
    let stroke_x2 = cl + 220;
    let stroke_y = ct + 120;
    shim.ok(
        "drag",
        json!({"x1": stroke_x1, "y1": stroke_y, "x2": stroke_x2, "y2": stroke_y}),
    );
    let (_, after_first) = shim.screenshot_until(Duration::from_secs(3), |img| {
        diff_bbox_in(&before_first, img, canvas).is_some()
    });

    let first_diff = diff_bbox_in(&before_first, &after_first, canvas)
        .unwrap_or_else(|| panic!("first drag in Pinta drew nothing on canvas {canvas:?}"));

    // A stray line from canvas (0, 0) pulls the diff top-left all the way to (cl, ct)!
    assert!(
        first_diff.0 >= stroke_x1.saturating_sub(25) && first_diff.1 >= stroke_y.saturating_sub(25),
        "first drag on Pinta drew a stray line toward canvas corner! \
         canvas={canvas:?}, stroke=({stroke_x1},{stroke_y})->({stroke_x2},{stroke_y}), \
         diff_bbox={first_diff:?}"
    );

    // 2. 40-point sine wave with 160px peak-to-peak amplitude (radius 80px).
    let before_wave = after_first;
    let cx_start = cl + 60;
    let cx_width = (cr - cl).saturating_sub(120).min(480);
    let cy_mid = ct + (cb - ct) / 2;
    let amp = 80.0_f64;
    let wave_pts: Vec<_> = (0..40)
        .map(|i| {
            let t = i as f64 / 39.0;
            let x = cx_start + (t * cx_width as f64).round() as u32;
            let y = (cy_mid as f64 + (t * 4.0 * std::f64::consts::PI).sin() * amp).round() as u32;
            json!([x, y])
        })
        .collect();

    let started = Instant::now();
    shim.ok("drag", json!({"points": wave_pts}));
    let took = started.elapsed();
    let (_, after_wave) = shim.screenshot_until(Duration::from_secs(3), |img| {
        diff_bbox_in(&before_wave, img, canvas).is_some()
    });

    let wave_diff = diff_bbox_in(&before_wave, &after_wave, canvas)
        .unwrap_or_else(|| panic!("sine wave drag in Pinta drew nothing on canvas {canvas:?}"));
    let wave_height = wave_diff.3 - wave_diff.1;

    assert!(
        wave_height >= 130,
        "Pinta sine wave collapsed vertically! Expected height >= 130px (amp=80 => ~160px), \
         got {wave_height}px (bbox={wave_diff:?}, took={took:?})"
    );
    assert!(
        took < Duration::from_secs(6),
        "40-point Pinta sine wave was too slow: {took:?}"
    );
}

/// Finds the largest bright-white interior canvas region (Pinta's default blank white canvas).
fn find_white_canvas(img: &Image) -> Option<(u32, u32, u32, u32)> {
    let is_white = |x: u32, y: u32| {
        let p = img.pixel(x, y);
        p[0] >= 245 && p[1] >= 245 && p[2] >= 245
    };
    // Scan middle of screen to find a white pixel inside the canvas, then expand bounds.
    let mut best: Option<(u32, u32, u32, u32)> = None;
    for y in (100..img.height.saturating_sub(80)).step_by(4) {
        let mut x = 80;
        while x < img.width.saturating_sub(80) {
            if is_white(x, y) {
                let start = x;
                while x < img.width.saturating_sub(80) && is_white(x, y) {
                    x += 1;
                }
                if x - start >= 250 {
                    // Found a wide white span at row y; expand vertically at its center.
                    let mid_x = (start + x) / 2;
                    let mut top = y;
                    while top > 0 && is_white(mid_x, top - 1) {
                        top -= 1;
                    }
                    let mut bot = y;
                    while bot + 1 < img.height && is_white(mid_x, bot + 1) {
                        bot += 1;
                    }
                    let mut left = start;
                    while left > 0 && is_white(left - 1, (top + bot) / 2) {
                        left -= 1;
                    }
                    let mut right = x - 1;
                    while right + 1 < img.width && is_white(right + 1, (top + bot) / 2) {
                        right += 1;
                    }
                    let area = (right - left) * (bot - top);
                    let best_area = best.map_or(0, |(l, t, r, b)| (r - l) * (b - t));
                    if area > best_area {
                        best = Some((left, top, right, bot));
                    }
                }
            } else {
                x += 1;
            }
        }
    }
    best
}

/// Bounding box of pixels inside `region` (inset by 2px) that changed between `before` and `after`.
fn diff_bbox_in(
    before: &Image,
    after: &Image,
    (l, t, r, b): (u32, u32, u32, u32),
) -> Option<(u32, u32, u32, u32)> {
    let mut found: Option<(u32, u32, u32, u32)> = None;
    for y in (t + 2)..=b.saturating_sub(2) {
        for x in (l + 2)..=r.saturating_sub(2) {
            let p1 = before.pixel(x, y);
            let p2 = after.pixel(x, y);
            let changed = p1.iter().zip(p2).any(|(a, b)| a.abs_diff(b) > 24);
            if changed {
                found = Some(match found {
                    None => (x, y, x, y),
                    Some((fl, ft, fr, fb)) => (fl.min(x), ft.min(y), fr.max(x), fb.max(y)),
                });
            }
        }
    }
    found
}
