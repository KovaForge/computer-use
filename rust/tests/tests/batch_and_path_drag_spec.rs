//! Black-box specs for batched input execution, settle timing, multi-point
//! drag paths, and direct framebuffer reference crops.
#![forbid(unsafe_code)]

#[path = "../spec25/mod.rs"]
mod spec25;

use std::fs;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spec25::probe::{BTN_LEFT, Event};
use spec25::{Agent, Image};

fn px(v: f64) -> i64 {
    v.floor() as i64
}

fn decode_rgb(path: &std::path::Path) -> (u32, u32, Vec<u8>) {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let mut reader = png::Decoder::new(bytes.as_slice()).read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    let rgb = match info.color_type {
        png::ColorType::Rgb => buf,
        png::ColorType::Rgba => buf
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|[r, g, b, _]| [*r, *g, *b])
            .collect(),
        other => panic!("unexpected PNG colour type {other:?}"),
    };
    (info.width, info.height, rgb)
}

fn check_continuous_path(a: &mut Agent, args: Value, waypoints: &[(i64, i64)]) {
    let mark = a.probe.mark();
    let reply = a.shim.ok("drag", args);
    assert!(!reply.is_error(), "{}", reply.raw);
    a.probe.wait_for(mark, |e| {
        e.iter()
            .any(|e| matches!(e, Event::Button { pressed: false, .. }))
    });
    let events = a.probe.settle(mark);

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
    assert_eq!(
        buttons.len(),
        2,
        "a multi-point drag must press once and release once without lifting: {events:?}"
    );
    let (press, release) = (buttons[0], buttons[1]);
    let first = waypoints[0];
    let last = *waypoints.last().unwrap();
    assert_eq!(
        (press.1, press.2, press.3, press.4),
        (BTN_LEFT, true, first.0, first.1)
    );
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
    assert!(!held.is_empty(), "pointer must move while held: {events:?}");

    // Every waypoint after the start must appear in order in held motions.
    let mut cursor = 0;
    for &wp in &waypoints[1..] {
        let found = held[cursor..].iter().position(|&p| p == wp);
        assert!(
            found.is_some(),
            "waypoint {wp:?} missing in order from held motions {held:?}"
        );
        cursor += found.unwrap();
    }
    assert_eq!(held.last(), Some(&last));
}

#[test]
fn drag_points_supports_tuples_and_objects_as_one_continuous_stroke() {
    let mut a = Agent::with_probe();

    check_continuous_path(
        &mut a,
        json!({"points": [[100, 100], [300, 120], [450, 320], [220, 480]]}),
        &[(100, 100), (300, 120), (450, 320), (220, 480)],
    );

    check_continuous_path(
        &mut a,
        json!({"points": [
            {"x": 150, "y": 200},
            {"x": 350, "y": 250},
            {"x": 500, "y": 150}
        ]}),
        &[(150, 200), (350, 250), (500, 150)],
    );
}

#[test]
fn drag_points_rejects_bad_arguments_and_off_screen_before_pressing() {
    let mut a = Agent::with_probe();
    let too_many: Vec<Value> = (0..201).map(|i| json!([10 + (i % 500), 100])).collect();
    let cases = [
        json!({"points": []}),
        json!({"points": [[10, 20]]}),
        json!({"points": too_many}),
        json!({"points": [[10, 20], [30, 40]], "x1": 10, "y1": 20, "x2": 30, "y2": 40}),
        json!({"points": [[10, -5], [30, 40]]}),
        json!({"points": [[10, 20], [30]]}),
        json!({"points": [[10, 20], {"x": 30}]}),
        json!({"points": [[100, 100], [5000, 100]]}),
    ];
    for args in cases {
        let mark = a.probe.mark();
        let reply = a.shim.call("drag", args.clone());
        assert!(
            reply.is_error(),
            "expected error for {args}, got {}",
            reply.raw
        );
        let events = a.probe.settle(mark);
        let pressed = events
            .iter()
            .any(|e| matches!(e, Event::Button { pressed: true, .. }));
        assert!(
            !pressed,
            "bad drag {args} must not press the button: {events:?}"
        );
    }
}

#[test]
fn batch_of_many_drags_runs_without_per_step_settle_stalls() {
    let mut a = Agent::with_probe();
    let mark = a.probe.mark();

    let mut steps = Vec::new();
    for i in 0..30u32 {
        let y = 80 + (i % 15) * 40;
        if i % 3 == 0 {
            steps.push(json!({
                "action": "drag",
                "points": [[100, y], [180, y + 12], [260, y - 8], [340, y]]
            }));
        } else {
            steps.push(json!({
                "action": "drag",
                "x1": 100,
                "y1": y,
                "x2": 240,
                "y2": y + 10
            }));
        }
    }

    let started = Instant::now();
    let reply = a
        .shim
        .ok("batch", json!({"steps": steps, "screenshot": false}));
    let took = started.elapsed();

    assert!(
        took < Duration::from_secs(4),
        "30 batched drags took {took:?} — per-step settle stall regression: {}",
        reply.text()
    );

    let ok = a.probe.wait_for(mark, |e| {
        let releases = e
            .iter()
            .filter(|e| matches!(e, Event::Button { pressed: false, .. }))
            .count();
        releases >= 30
    });
    let events = a.probe.settle(mark);
    assert!(ok, "all 30 drags must reach the probe: {events:?}");
    let presses = events
        .iter()
        .filter(|e| matches!(e, Event::Button { pressed: true, .. }))
        .count();
    let releases = events
        .iter()
        .filter(|e| matches!(e, Event::Button { pressed: false, .. }))
        .count();
    assert_eq!((presses, releases), (30, 30), "30 presses and 30 releases");

    // A batch ending with `screenshot: true` captures the settled screen after the last drag.
    let before = a.shim.screenshot();
    let with_shot = a.shim.ok(
        "batch",
        json!({
            "steps": [
                {"action": "drag", "points": [[400, 200], [500, 240], [600, 200]]},
                {"action": "drag", "x1": 600, "y1": 200, "x2": 700, "y2": 300}
            ],
            "screenshot": true
        }),
    );
    let shot = Image::from_result(&with_shot.raw["result"]);
    assert_eq!((shot.width, shot.height), (1280, 800));
    assert!(
        shot != before,
        "batch screenshot must show post-drag repaint"
    );
    assert!(
        a.shim.screenshot() == shot,
        "batch screenshot must match settled screen after the last step"
    );
}

#[test]
fn direct_reference_crop_matches_full_screenshot_for_path_drags() {
    let mut a = Agent::with_probe();
    // Trigger distinct content on the probe, then capture the ground-truth screen.
    a.shim.ok("click", json!({"x": 200, "y": 150}));
    let shot_before_top = a.shim.screenshot();
    a.shim.ok(
        "drag",
        json!({"points": [[100, 100], [240, 140], [320, 220]]}),
    );
    let shot_before_bottom = a.shim.screenshot();
    a.shim
        .ok("drag", json!({"points": [[1200, 740], [1120, 700]]}));

    a.shim.ok(
        "save_workflow",
        json!({
            "name": "crop-check",
            "description": "Checks 64x64 reference crops across top and bottom of screen.",
            "from_step": 2,
            "to_step": 3
        }),
    );

    let wf_dir = a
        .env
        .path("home")
        .join(".local/share/hypr-computer/workflows/crop-check");

    for (file, full, (x, y)) in [
        ("step-1.png", &shot_before_top, (100u32, 100u32)),
        ("step-2.png", &shot_before_bottom, (1200u32, 740u32)),
    ] {
        let (w, h, rgb) = decode_rgb(&wf_dir.join(file));
        assert_eq!((w, h), (64, 64), "{file} must be 64x64");
        let left = x.saturating_sub(32).min(1280 - 64);
        let top = y.saturating_sub(32).min(800 - 64);
        for row in 0..64u32 {
            for col in 0..64u32 {
                let i = ((row * 64 + col) * 3) as usize;
                let got = [rgb[i], rgb[i + 1], rgb[i + 2]];
                let want = full.pixel(left + col, top + row);
                assert_eq!(
                    got,
                    want,
                    "{file} mismatch at crop ({col}, {row}) -> screen ({}, {})",
                    left + col,
                    top + row
                );
            }
        }
    }
}
