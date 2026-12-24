//! Live (#36), #24: an agent killed with `kill -9` leaves nothing behind
//! (its screen, apps and view go at once), and two real Claude Codes work
//! at once, each on its own screen, neither reaching the other's.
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
use live::{Live, bin, processes_mentioning, token, wait_for_events, wait_until};

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn an_agent_killed_with_kill_9_leaves_nothing_behind() {
    let live = Live::start();
    let log = live.app_log();
    let mut claude = live.claude(&format!(
        "You are checking a tool server, hypr-computer, that drives a screen of your own \
         (never the user's). Use only its tools. First call launch_app with app \"{}\" and \
         args [\"--log\", \"{}\"]. Then call its screenshot tool, again and again, one call \
         at a time, at most 20 times. Then reply with the word DONE.",
        bin("hc-test-app").display(),
        log.path().display()
    ));
    claude.wait_until("its app started", Duration::from_secs(90), |t| {
        t.calls_of("launch_app").iter().any(|c| c.ok())
    });
    let screen = live.runtime_dir().join("hypr-computer/screen-1");
    assert!(screen.exists(), "{}", live.report());
    assert!(
        !processes_mentioning(log.path()).is_empty(),
        "the app isn't running"
    );
    assert!(
        wait_until(Duration::from_secs(20), || !live
            .desk
            .mapped_views()
            .is_empty()),
        "the agent's view never opened\n{}",
        live.report()
    );

    claude.kill_9();
    let gone = wait_until(Duration::from_secs(5), || {
        processes_mentioning(log.path()).is_empty()
            && !screen.exists()
            && live.desk.mapped_views().is_empty()
    });
    assert!(
        gone,
        "5 s after the agent was killed: app running: {}, screen dir there: {}, views: {:?}\n{}",
        !processes_mentioning(log.path()).is_empty(),
        screen.exists(),
        live.desk.mapped_views(),
        live.report()
    );
    // The daemon carries on: the next agent works.
    let next = live.run_claude(&steps(&["screenshot".to_owned()]));
    assert!(next.only("screenshot").ok(), "{}", next.describe());
    live.end();
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn two_agents_work_at_once_each_on_its_own_screen() {
    let live = Live::start();
    let agents: Vec<_> = ["first", "second"]
        .iter()
        .map(|which| {
            let log = live.app_log();
            let text = token(&format!("hc{which}"));
            let claude = live.claude(&steps(&[
                format!(
                    "launch_app with app \"{}\" and args [\"--log\", \"{}\"]",
                    bin("hc-test-app").display(),
                    log.path().display()
                ),
                format!("type with text \"{text}\""),
                "screenshot".to_owned(),
            ]));
            (claude, log, text)
        })
        .collect();
    // Both at work at the same time: two screens.
    assert!(
        wait_until(Duration::from_secs(90), || {
            (1..=2).all(|n| {
                live.runtime_dir()
                    .join(format!("hypr-computer/screen-{n}"))
                    .exists()
            })
        }),
        "two agents at once must get two screens\n{}",
        live.report()
    );
    let mut typed = Vec::new();
    for (claude, log, text) in agents {
        let t = claude.finish();
        for tool in ["launch_app", "type", "screenshot"] {
            assert!(t.only(tool).ok(), "{tool} failed:\n{}", t.describe());
        }
        let events = wait_for_events(&log, Duration::from_secs(5), |e| {
            e.iter()
                .filter_map(|e| e["text"].as_str())
                .collect::<String>()
                .contains(&text)
        });
        let got: String = events.iter().filter_map(|e| e["text"].as_str()).collect();
        typed.push((text, got));
    }
    let (a, b) = (&typed[0], &typed[1]);
    assert!(
        a.1.contains(&a.0) && !a.1.contains(&b.0) && b.1.contains(&b.0) && !b.1.contains(&a.0),
        "each agent's app must get its own agent's text, and only that: {typed:?}"
    );
    live.end();
}
