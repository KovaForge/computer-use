//! FORK PATCH: #3: `mouse_down`, `mouse_up`, and `drag` with `release: false`
//! let an agent hold a pointer button across screenshots, moves, and keys.
#![forbid(unsafe_code)]

#[path = "../spec28/mod.rs"]
mod spec28;

use serde_json::json;
use spec28::World;
use spec28::probe::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Event};

fn px(v: f64) -> i64 {
    v.floor() as i64
}

#[test]
fn mouse_down_move_screenshot_escape_mouse_up() {
    let mut world = World::new();
    let mut a = world.agent("alpha");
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
    let mut world = World::new();
    let mut a = world.agent("alpha");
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
    let mut world = World::new();
    let mut a = world.agent("alpha");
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

#[test]
fn stop_mid_followup_call_releases_held_button() {
    let mut world = World::new();
    let mut a = world.slow_agent("alpha");
    let mark = a.probe.mark();

    a.shim
        .ok("mouse_down", json!({"x": 200, "y": 180, "button": "left"}));
    assert!(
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
        }),
        "expected initial left button press"
    );

    let req = a.shim.begin_request(
        "tools/call",
        json!({"name": "type", "arguments": {"text": "abcdefgh"}}),
    );
    assert!(
        a.probe
            .wait_for(mark, |e| e.iter().any(|e| matches!(e, Event::Key { .. }))),
        "expected follow-up type call to be in flight"
    );

    world.user_runs(&["stop"]);
    let reply = spec28::Reply {
        raw: a.shim.answer(req, spec28::TIMEOUT),
    };
    assert!(
        reply.is_error(),
        "stopped follow-up call should fail: {:?}",
        reply.raw
    );
    assert!(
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
        }),
        "held button must be released when stopped mid-call"
    );
}
