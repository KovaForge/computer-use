//! #138: while the user has taken over an agent's screen (#30), its batch
//! waits: one called then waits before its first step, and one already
//! running finishes its step in progress, then waits before the next. Once
//! handed back, the rest runs, once, and the reply says the user took over.
//! Written from the spec alone; spec138/ says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../spec138/result.rs"]
mod batch_result;
#[path = "../spec30/mod.rs"]
mod spec30;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::time::Duration;

use batch_result::{batch, is_error, step_numbers, text};
use serde_json::json;
use spec30::probe::{Probe, presses, typed};
use spec30::{HEIGHT, TIMEOUT, WAITS, WIDTH, World, one_press_at};

/// The slow app of #28's tests: it answers the screen's pings this late, so
/// long text takes a while to type.
const SLOW: Duration = Duration::from_millis(400);

/// How much a slow app is typed in one step: long enough to still be typing
/// when the user clicks in, short enough to finish well within [`TIMEOUT`].
const LONG: usize = 1000;

fn took_over_once(said: &str) -> bool {
    said.to_lowercase().matches("took over").count() == 1
}

#[test]
fn a_batch_called_during_a_take_over_waits_then_runs_once() {
    let mut w = World::new();
    let mut agent = w.agent("batch-agent");
    w.take_over(&agent, 640.0, 400.0);

    let mark = agent.probe().mark();
    let id = agent.begin(
        "batch",
        batch(json!([
            {"action": "click", "x": 100, "y": 100},
            {"action": "type", "text": "ok"},
        ])),
    );
    agent.assert_waits(id, WAITS, "a batch");
    assert!(
        presses(&agent.probe().since(mark)).is_empty()
            && typed(&agent.probe().since(mark)).is_empty(),
        "a step of the batch reached the screen while the user had it: {:?}",
        agent.probe().since(mark)
    );

    w.user_gives();
    let reply = agent.finish(id, TIMEOUT);
    assert!(
        !is_error(&reply.raw),
        "the batch must run after the hand-back: {}",
        reply.raw
    );
    assert_eq!(step_numbers(&reply.raw), [1, 2], "{}", reply.raw);
    assert!(
        took_over_once(&text(&reply.raw)),
        "the reply must say, once, that the user took over the screen: {}",
        reply.raw
    );
    agent
        .probe()
        .wait_for(mark, |e| !presses(e).is_empty() && typed(e) == "ok");
    let got = agent.probe().settle(mark);
    assert!(
        one_press_at(&presses(&got), 100.0, 100.0) && typed(&got) == "ok",
        "each step once, after the hand-back: {got:?}"
    );
}

#[test]
fn a_take_over_during_a_batch_holds_its_next_step_until_handed_back() {
    let mut w = World::new();
    let mut agent = w.bare_agent("batch-agent");
    let probe = Probe::start_slow(&w.desk.screen(agent.session), SLOW);
    assert_eq!((probe.width, probe.height), (WIDTH as i32, HEIGHT as i32));
    probe.wait_keyboard_focus();
    agent.probe = Some(probe);
    let long = "x".repeat(LONG);

    let mark = agent.probe().mark();
    let id = agent.begin(
        "batch",
        batch(json!([
            {"action": "type", "text": long},
            {"action": "click", "x": 100, "y": 100},
            {"action": "type", "text": "y"},
        ])),
    );
    let started = agent.probe().wait_for(mark, |e| !typed(e).is_empty());
    assert!(started, "step 1 never started typing");
    w.user_clicks(agent.session, 640.0, 400.0);
    // The user's pointer reaches the screen once step 1 has finished.
    w.wait_taken_over(&agent, 640.0, 400.0);
    agent.assert_waits(id, WAITS, "a batch whose user took over mid-way");
    let during = agent.probe().since(mark);
    assert!(
        presses(&during).is_empty() && !typed(&during).contains('y'),
        "step 2 or 3 reached the screen while the user had it: {during:?}"
    );

    w.user_gives();
    let reply = agent.finish(id, Duration::from_secs(60));
    assert!(
        !is_error(&reply.raw),
        "the batch must finish after the hand-back: {}",
        reply.raw
    );
    assert_eq!(step_numbers(&reply.raw), [1, 2, 3], "{}", reply.raw);
    assert!(
        took_over_once(&text(&reply.raw)),
        "the reply must say, once, that the user took over the screen: {}",
        reply.raw
    );
    agent
        .probe()
        .wait_for(mark, |e| !presses(e).is_empty() && typed(e).ends_with('y'));
    let got = agent.probe().settle(mark);
    assert!(
        one_press_at(&presses(&got), 100.0, 100.0),
        "step 2's click must land once, after the hand-back: {got:?}"
    );
    assert_eq!(typed(&got), format!("{long}y"), "step 1 whole, then step 3");
}
