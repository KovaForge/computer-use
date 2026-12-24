//! Live (#36), #30: the user takes over a real Claude Code's screen, by a
//! click into its live view on the test's desktop (never the machine's own)
//! or with `hypr-computer take`; the agent's calls wait, and once the user
//! hands back (Escape twice in the view, or `hypr-computer give`) the
//! waiting call goes on and says the user took over.
//! See rust/tests/live/mod.rs for the world it runs in.
#![forbid(unsafe_code)]

#[path = "../live/mod.rs"]
mod live;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::thread;
use std::time::Duration;

use live::{Claude, Live, wait_until};
use view_support::VIEWS_WORKSPACE;
use view_support::host::BTN_LEFT;

const AGENT: &str = "claude-code";

/// How long the user keeps the screen.
const HELD: Duration = Duration::from_secs(8);

const LOOK: &str = "You are checking a tool server, hypr-computer, that drives a screen of \
    your own (never the user's). Use only its tools. Call its screenshot tool 4 times, one call \
    at a time. A call may take a while to answer: wait for it. If a call says the screen is \
    still starting, call it again. Then reply with the word DONE.";

/// Waits until the daemon's log says `needle`.
fn logged(live: &Live, needle: &str) {
    assert!(
        wait_until(Duration::from_secs(20), || live
            .daemon
            .log()
            .contains(needle)),
        "the daemon never logged {needle:?}\n{}",
        live.report()
    );
}

/// Starts the agent and waits for its first screenshot; returns how many of
/// its calls were answered by then.
fn working(live: &Live) -> Claude {
    let mut claude = live.claude(LOOK);
    claude.wait_until("its first screenshot", Duration::from_secs(90), |t| {
        t.calls_of("screenshot").iter().any(|c| c.ok())
    });
    claude
}

/// While the user holds the screen, no call of the agent's is answered
/// (one already under way may finish); after they hand back, the waiting
/// call works and says the user took over.
fn holds_then_goes_on(live: &Live, claude: &mut Claude, give: impl FnOnce()) {
    let before = claude
        .transcript()
        .calls()
        .iter()
        .filter(|c| c.answered)
        .count();
    thread::sleep(HELD);
    let t = claude.transcript();
    let during = t.calls().iter().filter(|c| c.answered).count();
    assert!(
        during <= before + 1,
        "calls were answered while the user had the agent's screen:\n{}",
        t.describe()
    );
    assert!(
        t.calls().iter().any(|c| !c.answered),
        "no call of the agent's was waiting while the user had its screen:\n{}",
        t.describe()
    );
    give();
    logged(live, "handed its screen back");
    let t = claude.wait_until("the waiting call's answer", Duration::from_secs(30), |t| {
        t.calls()
            .iter()
            .any(|c| c.ok() && c.text.contains("took over"))
    });
    let call = t
        .calls()
        .into_iter()
        .find(|c| c.text.contains("took over"))
        .unwrap();
    assert!(
        call.tool == "screenshot" && call.images == 1,
        "the call that waited must then run, as usual:\n{}",
        t.describe()
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn a_click_into_the_live_view_takes_over_and_escape_twice_hands_back() {
    let live = Live::start();
    let mut claude = working(&live);
    let title = format!("{AGENT} (session 1)");
    let mut view = None;
    assert!(
        wait_until(Duration::from_secs(20), || {
            view = live
                .desk
                .mapped_views()
                .into_iter()
                .find(|v| v.title.contains(&title));
            view.is_some()
        }),
        "the agent's live view never opened, titled {title:?}\n{}",
        live.report()
    );
    let address = view.unwrap().address.unwrap();
    // The user goes to the views' workspace, and clicks into the view.
    live.desk.hypr.user_shows_workspace(VIEWS_WORKSPACE);
    live.desk
        .host
        .click(&address, (640.0, 400.0), BTN_LEFT)
        .unwrap_or_else(|e| panic!("the user can't click the view: {e}"));
    logged(&live, "the user took over its screen");
    holds_then_goes_on(&live, &mut claude, || {
        live.desk
            .host
            .keys(&address, &["Escape", "Escape"])
            .unwrap_or_else(|e| panic!("the user can't press keys in the view: {e}"));
    });
    claude.finish();
    live.end();
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn take_and_give_hold_an_agents_calls_and_let_them_go_on() {
    let live = Live::start();
    let mut claude = working(&live);
    let said = live.user_runs(&["take", AGENT]);
    assert!(said.contains(AGENT), "`take` must name the agent: {said}");
    logged(&live, "the user took over its screen");
    holds_then_goes_on(&live, &mut claude, || {
        let said = live.user_runs(&["give"]);
        assert!(said.contains(AGENT), "`give` must name the agent: {said}");
    });
    claude.finish();
    let ran = live.hypr_computer(&["give"]);
    assert!(
        !ran.success,
        "`give` with nothing taken over must fail: {}",
        ran.stdout
    );
    live.end();
}
