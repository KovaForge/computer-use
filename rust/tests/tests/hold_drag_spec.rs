//! FORK PATCH: #3: `mouse_down`, `mouse_up`, and `drag` with `release: false`
//! let an agent hold a pointer button across screenshots, moves, and keys.
#![forbid(unsafe_code)]

#[path = "../spec25/mod.rs"]
mod spec25;

use serde_json::json;
use spec25::Agent;
use spec25::probe::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Event};

fn px(v: f64) -> i64 {
    v.floor() as i64
}

#[test]
fn mouse_down_move_screenshot_escape_mouse_up() {
    let mut a = Agent::with_probe();
    let mark = a.probe.mark();

    a.shim
        .ok("mouse_down", json!({"x": 150, "y": 120, "button": "left"}));
    a.probe.wait_for(mark, |e| {
        e.iter().any(|e| {
            matches!(
                e,
                Event::Button {
                    button: BTN_LEFT,
                    pressed: true,
                    ..
                }
            )
        })
    });

    a.shim.ok("move", json!({"x": 450, "y": 320}));
    let shot = a.shim.call("screenshot", json!({}));
    assert!(!shot.is_error(), "{:?}", shot.raw);
    a.shim.ok("key", json!({"keys": "Escape"}));
    a.probe.wait_for(mark, |e| {
        e.iter()
            .any(|e| matches!(e, Event::Key { pressed: true, .. }))
    });

    let events_mid = a.probe.settle(mark);
    assert!(
        !events_mid.iter().any(|e| matches!(
            e,
            Event::Button {
                button: BTN_LEFT,
                pressed: false,
                ..
            }
        )),
        "button must remain held until mouse_up: {events_mid:?}"
    );

    a.shim.ok("mouse_up", json!({"button": "left"}));
    a.probe.wait_for(mark, |e| {
        e.iter().any(|e| {
            matches!(
                e,
                Event::Button {
                    button: BTN_LEFT,
                    pressed: false,
                    ..
                }
            )
        })
    });
    let events = a.probe.settle(mark);
    let release = events.iter().find_map(|e| match e {
        Event::Button {
            button: BTN_LEFT,
            pressed: false,
            x,
            y,
            ..
        } => Some((px(*x), px(*y))),
        _ => None,
    });
    assert_eq!(release, Some((450, 320)), "{events:?}");
}

#[test]
fn drag_without_release_keeps_button_held_until_mouse_up() {
    let mut a = Agent::with_probe();
    let mark = a.probe.mark();

    let reply = a.shim.ok(
        "drag",
        json!({"x1": 100, "y1": 100, "x2": 400, "y2": 260, "release": false}),
    );
    let text = reply.text();
    assert!(text.contains("held"), "{text}");

    a.probe.wait_for(mark, |e| {
        e.iter().any(|e| {
            matches!(
                e,
                Event::Button {
                    button: BTN_LEFT,
                    pressed: true,
                    ..
                }
            )
        })
    });
    let mid = a.probe.settle(mark);
    assert!(
        !mid.iter().any(|e| matches!(
            e,
            Event::Button {
                button: BTN_LEFT,
                pressed: false,
                ..
            }
        )),
        "drag with release: false must leave button held: {mid:?}"
    );

    a.shim
        .ok("mouse_up", json!({"x": 420, "y": 280, "button": "left"}));
    a.probe.wait_for(mark, |e| {
        e.iter().any(|e| {
            matches!(
                e,
                Event::Button {
                    button: BTN_LEFT,
                    pressed: false,
                    ..
                }
            )
        })
    });
    let events = a.probe.settle(mark);
    let release = events.iter().find_map(|e| match e {
        Event::Button {
            button: BTN_LEFT,
            pressed: false,
            x,
            y,
            ..
        } => Some((px(*x), px(*y))),
        _ => None,
    });
    assert_eq!(release, Some((420, 280)), "{events:?}");
}

#[test]
fn mouse_down_and_up_support_other_buttons_and_validate_pairs() {
    let mut a = Agent::with_probe();
    let bad = a.shim.call("mouse_up", json!({"x": 100}));
    assert!(bad.is_error(), "partial coords must fail: {:?}", bad.raw);

    for (name, code) in [("right", BTN_RIGHT), ("middle", BTN_MIDDLE)] {
        let mark = a.probe.mark();
        a.shim
            .ok("mouse_down", json!({"x": 200, "y": 180, "button": name}));
        a.shim.ok("mouse_up", json!({"button": name}));
        a.probe.wait_for(mark, |e| {
            e.iter().any(
                |e| matches!(e, Event::Button { button, pressed: false, .. } if *button == code),
            )
        });
        let events = a.probe.settle(mark);
        let saw_press = events
            .iter()
            .any(|e| matches!(e, Event::Button { button, pressed: true, .. } if *button == code));
        assert!(saw_press, "expected {name} press: {events:?}");
    }
}
