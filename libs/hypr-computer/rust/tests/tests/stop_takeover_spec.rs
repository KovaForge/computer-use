//! #140 (#39's safety rules): a stop while the user has taken over an
//! agent's screen. The rule chosen in #30 (PR #86): a stopped agent's calls
//! are refused at once, taken over or not; a call already waiting on the
//! take-over is refused when its agent is stopped; the stop doesn't hand the
//! screen back, the user keeps it. Once resumed, the agent's calls wait again
//! until the user hands back, and the first call after the take-over gets
//! the "took over" note, even when a stop refused the call that waited.
//! Uses #30's helpers (spec30/): the fake desktop, views and the probe.
#![forbid(unsafe_code)]

#[path = "../spec30/mod.rs"]
mod spec30;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::time::{Duration, Instant};

use serde_json::json;
use spec30::probe::presses;
use spec30::{Agent, Reply, TIMEOUT, WAITS, World, buttons, one_press_at};

/// How soon a waiting call must be refused once the user runs `stop`.
const AT_ONCE: Duration = Duration::from_secs(3);

/// Fails the test unless `reply` is a stopped agent's refusal: a failed
/// tool call that says "Stopped by the user" and to ask the user.
#[track_caller]
fn assert_stopped(reply: &Reply, what: &str) {
    let text = reply.text();
    assert!(
        reply.raw.get("error").is_none()
            && reply.raw["result"]["isError"] == json!(true)
            && text.contains("Stopped by the user")
            && text.to_lowercase().contains("ask the user"),
        "{what}: a stopped agent's call must fail with \"Stopped by the user\" and tell it to \
         ask the user; it got {}",
        reply.raw
    );
}

/// `hypr-computer <args>`, which must succeed.
#[track_caller]
fn user_runs(w: &World, args: &[&str]) {
    let out = w.hypr_computer(args);
    assert!(
        out.status.success(),
        "`hypr-computer {}` failed: {}{}",
        args.join(" "),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Fails the test unless the user still has `agent`'s screen: their click
/// in its view reaches the app where they clicked.
#[track_caller]
fn assert_user_has_the_screen(w: &World, agent: &Agent, what: &str) {
    let mark = agent.probe().mark();
    w.user_clicks(agent.session, 900.0, 600.0);
    let ok = agent
        .probe()
        .wait_for(mark, |e| buttons(e).iter().any(|b| !b.1));
    assert!(
        ok && one_press_at(&agent.probe().presses_since(mark), 900.0, 600.0),
        "{what}: the user still has the screen, so their click must reach the app at \
         (900, 600): {:?}\n{}",
        agent.probe().since(mark),
        w.report()
    );
}

#[test]
fn a_call_waiting_on_a_take_over_is_refused_at_once_when_its_agent_is_stopped() {
    let mut w = World::new();
    let mut agent = w.agent("stopped-agent");
    w.take_over(&agent, 640.0, 400.0);

    let mark = agent.probe().mark();
    let id = agent.begin("click", json!({"x": 100, "y": 100}));
    agent.assert_waits(id, WAITS, "a click during the take-over");

    let stopping = Instant::now();
    user_runs(&w, &["stop"]);
    let reply = agent.finish(id, TIMEOUT);
    assert_stopped(&reply, "the click that was waiting on the take-over");
    assert!(
        stopping.elapsed() < AT_ONCE,
        "the waiting click was refused {:?} after the stop: it must be refused at once",
        stopping.elapsed()
    );
    // A new call while stopped and taken over is refused at once too.
    let id = agent.begin("screenshot", json!({}));
    let reply = agent.finish(id, AT_ONCE);
    assert_stopped(&reply, "a screenshot while stopped and taken over");
    let got = agent.probe().settle(mark);
    assert!(
        presses(&got).is_empty(),
        "the refused click reached the app: {got:?}"
    );

    assert_user_has_the_screen(&w, &agent, "after the stop");
    w.user_gives();
}

#[test]
fn after_resume_calls_wait_until_give_and_the_first_one_says_the_user_took_over() {
    let mut w = World::new();
    let mut agent = w.agent("stopped-agent");
    w.take_over(&agent, 640.0, 400.0);
    let id = agent.begin("click", json!({"x": 100, "y": 100}));
    agent.assert_waits(id, WAITS, "a click during the take-over");
    user_runs(&w, &["stop"]);
    assert_stopped(&agent.finish(id, TIMEOUT), "the waiting click");

    user_runs(&w, &["resume"]);
    assert_user_has_the_screen(&w, &agent, "after the resume");

    let mark = agent.probe().mark();
    let id = agent.begin("click", json!({"x": 200, "y": 300}));
    agent.assert_waits(
        id,
        WAITS,
        "a click after resume, while the user still has the screen",
    );
    assert!(
        agent.probe().presses_since(mark).is_empty(),
        "the agent's click landed while the user had its screen: {:?}",
        agent.probe().since(mark)
    );

    w.user_gives();
    let reply = agent.finish(id, TIMEOUT);
    assert!(
        !reply.is_error(),
        "the click that waited must run after the hand-back: {}",
        reply.raw
    );
    assert!(
        reply.says_taken_over(),
        "the first call after the take-over must say the user took over: {}",
        reply.raw
    );
    agent.probe().wait_for(mark, |e| !presses(e).is_empty());
    assert!(
        one_press_at(&agent.probe().presses_since(mark), 200.0, 300.0),
        "the click that waited must land once, at (200, 300): {:?}",
        agent.probe().since(mark)
    );
}

/// The user hands back while the agent is stopped. Its first call after
/// the resume is served, and is told the user took over: the call that
/// waited was refused, so no call has told it yet.
#[test]
fn a_hand_back_while_stopped_is_still_told_to_the_first_call_after_resume() {
    let mut w = World::new();
    let mut agent = w.agent("stopped-agent");
    w.take_over(&agent, 640.0, 400.0);
    let id = agent.begin("screenshot", json!({}));
    agent.assert_waits(id, WAITS, "a screenshot during the take-over");
    user_runs(&w, &["stop"]);
    assert_stopped(&agent.finish(id, TIMEOUT), "the waiting screenshot");

    w.user_gives();
    let reply = agent.call("screenshot", json!({}));
    assert_stopped(&reply, "a screenshot while stopped, after the hand-back");
    user_runs(&w, &["resume"]);

    let reply = agent.call("screenshot", json!({}));
    assert!(
        !reply.is_error(),
        "after the hand-back and resume the agent must be served: {}",
        reply.raw
    );
    assert!(
        reply.says_taken_over(),
        "the first call served after the take-over must say the user took over: {}",
        reply.raw
    );
    let again = agent.call("screenshot", json!({}));
    assert!(
        !again.says_taken_over(),
        "only the first call after a take-over says so: {}",
        again.raw
    );
}
