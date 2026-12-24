//! #140 (#39's safety rules): limits constrain agents, not the user.
//! Decision recorded in #140: during a take-over the user's input reaches
//! any app on the screen, even one outside an app limit, and under
//! read-only; the agent's calls still wait. After the hand-back the limits
//! apply to the agent again: the call that waited is checked against them
//! when it runs, and refused if they don't allow it. Uses #30's helpers
//! (spec30/); the limits are #31's `hypr-computer allow` (spec31/mod.rs).
//!
//! The app on the screen is #25's probe, started straight on the screen,
//! not through `launch_app`: no app limit names it.
#![forbid(unsafe_code)]

#[path = "../spec30/mod.rs"]
mod spec30;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use serde_json::json;
use spec30::probe::presses;
use spec30::{Reply, TIMEOUT, WAITS, World, buttons, one_press_at};

/// Each limit, and a word its refusal says.
const LIMITS: [(&[&str], &str); 2] = [
    (&["allow", "notes"], "app"),
    (&["allow", "--read-only"], "read-only"),
];

/// Fails the test unless `reply` is a limit's refusal: a failed tool call
/// that says `word` and tells the agent to ask the user.
#[track_caller]
fn assert_refused(reply: &Reply, word: &str, what: &str) {
    let text = reply.text().to_lowercase();
    assert!(
        reply.raw.get("error").is_none()
            && reply.raw["result"]["isError"] == json!(true)
            && text.contains("ask the user")
            && text.contains(word),
        "{what} must be refused by the limit, saying {word:?} and to ask the user; it got {}",
        reply.raw
    );
}

#[test]
fn during_a_take_over_the_users_input_reaches_an_app_the_limits_keep_from_agents() {
    for (limit, _) in LIMITS {
        let mut w = World::new();
        let agent = w.agent("limited-agent");
        let out = w.hypr_computer(limit);
        assert!(
            out.status.success(),
            "`hypr-computer {}` failed",
            limit.join(" ")
        );

        w.take_over(&agent, 640.0, 400.0);
        let probe = agent.probe();
        let mark = probe.mark();
        w.user_clicks(agent.session, 900.0, 600.0);
        let ok = probe.wait_for(mark, |e| buttons(e).iter().any(|b| !b.1));
        assert!(
            ok && one_press_at(&probe.presses_since(mark), 900.0, 600.0),
            "under `{}`, the user's click during the take-over must reach the app: {:?}\n{}",
            limit.join(" "),
            probe.since(mark),
            w.report()
        );
        let mark = probe.mark();
        w.user_presses(agent.session, &["h", "i"]);
        assert_eq!(
            probe.wait_typed(mark, "hi"),
            "hi",
            "under `{}`, the user's keys during the take-over must reach the app",
            limit.join(" ")
        );
        w.user_gives();
    }
}

#[test]
fn the_agents_call_waits_during_a_take_over_and_the_limits_apply_after_give() {
    for (limit, word) in LIMITS {
        let mut w = World::new();
        let mut agent = w.agent("limited-agent");
        let out = w.hypr_computer(limit);
        assert!(
            out.status.success(),
            "`hypr-computer {}` failed",
            limit.join(" ")
        );
        let what = format!("under `{}`, the agent's click", limit.join(" "));
        let reply = agent.call("click", json!({"x": 100, "y": 100}));
        assert_refused(&reply, word, &format!("{what} before the take-over"));

        w.take_over(&agent, 640.0, 400.0);
        let mark = agent.probe().mark();
        let id = agent.begin("click", json!({"x": 100, "y": 100}));
        agent.assert_waits(id, WAITS, &format!("{what} during the take-over"));

        w.user_gives();
        let reply = agent.finish(id, TIMEOUT);
        assert_refused(
            &reply,
            word,
            &format!("{what} that waited, after the hand-back"),
        );
        let got = agent.probe().settle(mark);
        assert!(
            presses(&got).is_empty(),
            "{what} that waited reached the app after the hand-back: {got:?}"
        );
        // The limit still holds for the calls after.
        let reply = agent.call("click", json!({"x": 100, "y": 100}));
        assert_refused(&reply, word, &format!("{what} after the hand-back"));
    }
}
