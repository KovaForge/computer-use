//! `hypr-computer status` while the user has an agent's screen: that agent
//! is `taken over` until the user hands back, the others `working`. The
//! interface is at the top of status_command_spec.rs; this file uses #30's
//! helpers (spec30/): the fake desktop, the views and the probe.
#![forbid(unsafe_code)]

#[path = "../spec30/mod.rs"]
mod spec30;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use spec30::{Agent, World};

/// `hypr-computer status`, which must exit 0; its lines.
#[track_caller]
fn status(w: &World) -> Vec<String> {
    let out = w.hypr_computer(&["status"]);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "`hypr-computer status` must exit 0 ({:?}): {stdout}{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

fn label(agent: &Agent) -> String {
    format!("{} (session {})", agent.name, agent.session)
}

/// Fails the test unless `lines` give each agent the state paired with it,
/// in a line of its own, and no other line for it.
#[track_caller]
fn assert_states(lines: &[String], states: &[(&Agent, &str)]) {
    for (agent, state) in states {
        let want = format!("{}: {state}", label(agent));
        let about: Vec<&String> = lines
            .iter()
            .filter(|l| l.starts_with(&format!("{}:", label(agent))))
            .collect();
        assert_eq!(
            about,
            vec![&want],
            "`hypr-computer status` must print {want:?} for {}, and no other line for it: \
             {lines:#?}",
            label(agent)
        );
    }
}

#[test]
fn an_agent_taken_over_with_take_shows_taken_over_until_give() {
    let mut w = World::new();
    let alpha = w.agent("alpha");
    let beta = w.agent("beta");
    assert_states(&status(&w), &[(&alpha, "working"), (&beta, "working")]);

    let out = w.hypr_computer(&["take", "beta"]);
    assert!(
        out.status.success(),
        "`hypr-computer take beta` failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let lines = status(&w);
    assert_states(&lines, &[(&alpha, "working"), (&beta, "taken over")]);
    // Status changes nothing: the user still has beta's screen.
    assert_eq!(status(&w), lines, "status must change nothing");
    w.wait_taken_over(&beta, 640.0, 400.0);

    w.user_gives();
    assert_states(&status(&w), &[(&alpha, "working"), (&beta, "working")]);
}

/// A click in an agent's view takes it over as `take` does.
#[test]
fn an_agent_taken_over_by_a_click_in_its_view_shows_taken_over() {
    let mut w = World::new();
    let alpha = w.agent("alpha");
    let beta = w.agent("beta");

    w.take_over(&alpha, 640.0, 400.0);

    assert_states(&status(&w), &[(&alpha, "taken over"), (&beta, "working")]);

    w.user_gives();
    assert_states(&status(&w), &[(&alpha, "working"), (&beta, "working")]);
}

/// Stopped wins over taken over: an agent the user has taken over and then
/// stopped shows `stopped`, and shows `taken over` again once resumed.
#[test]
fn an_agent_both_stopped_and_taken_over_shows_stopped() {
    let mut w = World::new();
    let alpha = w.agent("alpha");
    let beta = w.agent("beta");

    for args in [["take", "beta"], ["stop", "beta"]] {
        let out = w.hypr_computer(&args);
        assert!(
            out.status.success(),
            "`hypr-computer {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    w.wait_taken_over(&beta, 640.0, 400.0);

    assert_states(&status(&w), &[(&alpha, "working"), (&beta, "stopped")]);

    let out = w.hypr_computer(&["resume", "beta"]);
    assert!(
        out.status.success(),
        "`hypr-computer resume beta` failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_states(&status(&w), &[(&alpha, "working"), (&beta, "taken over")]);
}
