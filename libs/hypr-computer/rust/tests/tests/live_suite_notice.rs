//! Live (#36), #29: a real Claude Code at work gets a notice, from the
//! test's fake notification service on its private bus (never the
//! machine's own): it names the agent and says where to watch it; its Stop
//! button stops the agent until `hypr-computer resume`; and when an agent
//! ends, its notice says it is done.
//! See rust/tests/live/mod.rs for the world it runs in.
#![forbid(unsafe_code)]

#[path = "../live/mod.rs"]
mod live;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::time::Duration;

use live::claude::steps;
use live::{Call, Live, Notify, wait_until};

const AGENT: &str = "claude-code (session 1)";
/// FORK PATCH: #8
const NOTICE: &str = "claude-code is testing (session 1)";

const KEEP_LOOKING: &str = "You are checking a tool server, hypr-computer, that drives a \
    screen of your own (never the user's). Use only its tools. Call its screenshot tool, \
    again and again, one call at a time, at most 20 times in all. A call may fail, saying \
    the user stopped you: that is expected, so just make the next call. As soon as a \
    screenshot succeeds after such a failure, stop calling tools and reply with the word DONE.";

/// The agent's notice, once the service has shown it.
fn notice(live: &Live) -> (u32, Notify) {
    let mut found = None;
    let shown = wait_until(Duration::from_secs(60), || {
        found = live
            .notifications
            .notifies()
            .into_iter()
            .find(|n| n.replaces_id == 0 && n.text().contains(NOTICE));
        found.is_some()
    });
    assert!(
        shown,
        "the notification service never got a notice naming {NOTICE:?}: {:#?}\n{}",
        live.notifications.calls(),
        live.report()
    );
    let n = found.unwrap();
    (n.id.expect("the fake gave the notice an id"), n)
}

fn stopped(c: &Call) -> bool {
    c.is_error && c.text.contains("Stopped by the user")
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn the_notices_stop_button_stops_the_agent_until_resume() {
    let live = Live::start();
    let mut claude = live.claude(KEEP_LOOKING);
    let (id, n) = notice(&live);
    assert!(
        n.action_keys().contains(&"ok") && n.action_keys().contains(&"stop"),
        "the notice must have OK and Stop buttons: {n:?}"
    );
    assert!(
        n.text().contains("Super+0") || n.text().contains("hypr-computer watch"),
        "the notice must say where to watch the agent: {n:?}"
    );
    assert_eq!(
        n.expire_timeout, 0,
        "the notice must stay until answered: {n:?}"
    );
    claude.wait_until("its first screenshot", Duration::from_secs(90), |t| {
        t.calls_of("screenshot").iter().any(|c| c.ok())
    });

    live.notifications.press(id, "stop");
    claude.wait_until(
        "a call refused because it was stopped",
        Duration::from_secs(60),
        |t| t.calls().iter().any(stopped),
    );
    live.user_runs(&["resume", "claude-code"]);
    let t = claude.finish();
    let calls = t.calls();
    let first = calls.iter().position(stopped).unwrap();
    assert!(
        calls[first..]
            .iter()
            .any(|c| c.tool == "screenshot" && c.ok()),
        "after resume the agent must go on:\n{}",
        t.describe()
    );
    live.end();
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn an_agents_notice_says_it_is_done_when_it_ends() {
    let live = Live::start();
    let claude = live.run_claude(&steps(&["screenshot".to_owned()]));
    assert!(claude.only("screenshot").ok(), "{}", claude.describe());
    let (id, _) = notice(&live);
    let mut done = None;
    let replaced = wait_until(Duration::from_secs(20), || {
        done = live
            .notifications
            .notifies()
            .into_iter()
            .find(|n| n.replaces_id == id);
        done.is_some()
    });
    assert!(
        replaced,
        "the agent's notice was never replaced when it ended: {:#?}",
        live.notifications.calls()
    );
    let done = done.unwrap();
    assert!(
        done.text().contains(AGENT) && done.text().to_lowercase().contains("done"),
        "the replacement must say the agent is done: {done:?}"
    );
    assert!(
        done.action_keys().is_empty() && done.is_short_lived(),
        "the done notice has no buttons and goes away by itself: {done:?}"
    );
    live.end();
}
