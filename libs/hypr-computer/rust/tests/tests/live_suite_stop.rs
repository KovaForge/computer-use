//! Live (#36), #28: `hypr-computer stop <agent>` stops a real Claude Code
//! while it works: its calls fail with "Stopped by the user", its screen
//! stays, and `hypr-computer resume <agent>` lets it go on.
//! See rust/tests/live/mod.rs for the world it runs in.
#![forbid(unsafe_code)]

#[path = "../live/mod.rs"]
mod live;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::time::Duration;

use live::Live;
use live::claude::Transcript;

/// Claude Code's name, as it gives it to the shim.
const AGENT: &str = "claude-code";

/// Screenshots until the user has stopped it and let it go on.
const KEEP_LOOKING: &str = "You are checking a tool server, hypr-computer, that drives a \
    screen of your own (never the user's). Use only its tools. Call its screenshot tool, \
    again and again, one call at a time, at most 20 times in all. A call may fail, saying \
    the user stopped you: that is expected, so just make the next call. As soon as a \
    screenshot succeeds after such a failure, stop calling tools and reply with the word DONE.";

fn stopped(t: &Transcript) -> bool {
    t.calls().iter().any(stopped_call)
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn stop_halts_a_working_agent_and_resume_lets_it_go_on() {
    let live = Live::start();
    let mut claude = live.claude(KEEP_LOOKING);
    claude.wait_until("its first screenshot", Duration::from_secs(90), |t| {
        t.calls_of("screenshot").iter().any(|c| c.ok())
    });

    let said = live.user_runs(&["stop", AGENT]);
    assert!(
        said.contains(AGENT),
        "`hypr-computer stop {AGENT}` must name the agent it stopped: {said}"
    );
    claude.wait_until(
        "a call refused because it was stopped",
        Duration::from_secs(90),
        stopped,
    );
    assert!(
        live.runtime_dir()
            .join("hypr-computer/screen-1/wayland")
            .exists(),
        "a stopped agent's screen must stay\n{}",
        live.report()
    );

    let said = live.user_runs(&["resume", AGENT]);
    assert!(
        said.contains(AGENT),
        "`hypr-computer resume {AGENT}` must name the agent: {said}"
    );
    let t = claude.finish();
    let calls = t.calls();
    let first_refused = calls.iter().position(stopped_call).unwrap();
    assert!(
        calls[first_refused..]
            .iter()
            .any(|c| c.tool == "screenshot" && c.ok() && c.images == 1),
        "after resume, the agent's screenshot must work again:\n{}",
        t.describe()
    );

    let records = live.action_log();
    let results: Vec<&str> = records
        .iter()
        .filter(|r| r["tool"] == "screenshot")
        .filter_map(|r| r["result"].as_str())
        .collect();
    assert!(
        results.contains(&"ok") && results.iter().any(|r| *r != "ok"),
        "the action log must show the refused calls too: {records:?}"
    );
    live.end();
}

fn stopped_call(c: &live::Call) -> bool {
    c.is_error && c.text.contains("Stopped by the user")
}
