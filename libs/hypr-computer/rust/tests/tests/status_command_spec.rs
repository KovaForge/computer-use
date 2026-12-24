//! `hypr-computer status`: who is stopped. The user pressed Stop on an
//! agent's notice, later ran `hypr-computer resume`, and thought they had
//! resumed earlier than they had; nothing showed them which agents were
//! stopped. Written from the ticket's spec alone; uses #29's helpers
//! (spec29/), which also give each agent its notice.
//!
//! The interface these tests assume:
//! - `hypr-computer status` asks the daemon on its control socket (line
//!   `status`), exits 0, and changes nothing.
//! - It prints one line per connected agent, named as its live view names
//!   it: `<name> (session <n>): working`, `...: stopped` (by `stop`,
//!   `stop <agent>` or its notice's Stop, until resumed) or `...: taken over`.
//! - While stop-all is on (`hypr-computer stop`, until `hypr-computer
//!   resume`) it also prints a line, containing `hypr-computer resume`, that
//!   agents that start are stopped too. No other line names that command.
//! - With no agent connected it prints `No agent is working.` (and the
//!   stop-all line, when stop-all is on).
//! - `status` takes no argument: `hypr-computer status <anything>` is a
//!   usage error. `hypr-computer --help` lists `status`.
#![forbid(unsafe_code)]

#[path = "../spec29/mod.rs"]
mod spec29;
#[path = "../support/mod.rs"]
mod support;

use std::thread;
use std::time::{Duration, Instant};

use spec29::{Agent, Service, World};

const NO_AGENT: &str = "No agent is working.";

/// `hypr-computer status`, which must exit 0; its lines.
#[track_caller]
fn status(world: &World) -> Vec<String> {
    let ran = world.hypr_computer(&["status"]);
    assert!(
        ran.success,
        "`hypr-computer status` must exit 0: {}{}",
        ran.stdout, ran.stderr
    );
    ran.stdout
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

fn line(agent: &Agent, state: &str) -> String {
    format!("{}: {state}", agent.label())
}

/// Fails the test unless `lines` give each agent the state paired with it,
/// in a line of its own, and no other line for it.
#[track_caller]
fn assert_states(lines: &[String], states: &[(&Agent, &str)]) {
    for (agent, state) in states {
        let want = line(agent, state);
        let about: Vec<&String> = lines
            .iter()
            .filter(|l| l.starts_with(&format!("{}:", agent.label())))
            .collect();
        assert_eq!(
            about,
            vec![&want],
            "`hypr-computer status` must print {want:?} for {}, and no other line for it: \
             {lines:#?}",
            agent.label()
        );
    }
    assert!(
        !lines.iter().any(|l| l == NO_AGENT),
        "with agents connected, status must not say {NO_AGENT:?}: {lines:#?}"
    );
}

/// Whether `lines` say stop-all is on: a line naming `hypr-computer resume`.
fn says_stop_all(lines: &[String]) -> bool {
    lines.iter().any(|l| l.contains("hypr-computer resume"))
}

#[test]
fn status_names_each_working_agent_as_its_live_view_does() {
    let world = World::start(Service::Up);
    let mut first = world.agent("claude-code");
    let mut other = world.agent("codex");
    let mut second = world.agent("claude-code");
    for agent in [&mut first, &mut other, &mut second] {
        agent.assert_works();
    }

    let lines = status(&world);

    assert_states(
        &lines,
        &[
            (&first, "working"),
            (&other, "working"),
            (&second, "working"),
        ],
    );
    assert!(
        lines.contains(&"claude-code (session 1): working".to_owned())
            && lines.contains(&"claude-code (session 3): working".to_owned()),
        "two agents of one name are told apart by their session numbers: {lines:#?}"
    );
    assert!(
        !says_stop_all(&lines),
        "stop-all isn't on, so status must not mention `hypr-computer resume`: {lines:#?}"
    );
}

#[test]
fn an_agent_stopped_by_name_shows_stopped_until_it_is_resumed() {
    let world = World::start(Service::Up);
    let mut alpha = world.agent("alpha");
    let mut beta = world.agent("beta");
    alpha.assert_works();
    beta.assert_works();

    world.user_runs(&["stop", "alpha"]);
    assert!(alpha.is_stopped(), "`stop alpha` must stop alpha");

    let lines = status(&world);
    assert_states(&lines, &[(&alpha, "stopped"), (&beta, "working")]);
    assert!(
        !says_stop_all(&lines),
        "`stop alpha` isn't stop-all: status must not say agents that start are stopped: \
         {lines:#?}"
    );

    // Status changes nothing: alpha stays stopped, beta works, and asking
    // again says the same.
    assert!(alpha.is_stopped(), "alpha must stay stopped after status");
    beta.assert_works();
    assert_eq!(status(&world), lines, "status must change nothing");

    world.user_runs(&["resume", "alpha"]);
    alpha.assert_works();
    assert_states(&status(&world), &[(&alpha, "working"), (&beta, "working")]);
}

#[test]
fn an_agent_stopped_by_session_number_shows_stopped() {
    let world = World::start(Service::Up);
    let mut first = world.agent("claude-code");
    let mut second = world.agent("claude-code");
    first.assert_works();
    second.assert_works();

    world.user_runs(&["stop", "2"]);
    assert!(second.is_stopped(), "`stop 2` must stop session 2");

    assert_states(
        &status(&world),
        &[(&first, "working"), (&second, "stopped")],
    );
}

/// The case seen live: Stop on the notice, then `resume` later.
#[test]
fn an_agent_stopped_from_its_notice_shows_stopped_until_resume() {
    let world = World::start(Service::Up);
    let mut alpha = world.agent("alpha");
    let mut beta = world.agent("beta");
    let (id, _) = world.notice_of(&alpha);
    world.notice_of(&beta);

    world.notifications().press(id, "stop");
    alpha.assert_becomes_stopped();

    let lines = status(&world);
    assert_states(&lines, &[(&alpha, "stopped"), (&beta, "working")]);
    assert!(
        alpha.is_stopped(),
        "alpha must stay stopped after `hypr-computer status`"
    );
    beta.assert_works();

    world.user_runs(&["resume"]);
    alpha.assert_works();
    assert_states(&status(&world), &[(&alpha, "working"), (&beta, "working")]);
}

#[test]
fn stop_all_shows_every_agent_stopped_and_that_agents_that_start_are_stopped_too() {
    let world = World::start(Service::Up);
    let mut alpha = world.agent("alpha");
    let mut beta = world.agent("beta");
    alpha.assert_works();
    beta.assert_works();

    world.user_runs(&["stop"]);

    let lines = status(&world);
    assert_states(&lines, &[(&alpha, "stopped"), (&beta, "stopped")]);
    assert!(
        says_stop_all(&lines),
        "while stop-all is on, status must say agents that start are stopped too, and that \
         `hypr-computer resume` lets them go on: {lines:#?}"
    );

    // Status changed nothing: an agent that starts now is still stopped.
    let mut gamma = world.agent("gamma");
    assert!(
        gamma.is_stopped(),
        "stop-all must still be on after `hypr-computer status`"
    );
    let lines = status(&world);
    assert_states(
        &lines,
        &[(&alpha, "stopped"), (&beta, "stopped"), (&gamma, "stopped")],
    );
    assert!(says_stop_all(&lines), "{lines:#?}");

    world.user_runs(&["resume"]);
    alpha.assert_works();
    let lines = status(&world);
    assert_states(
        &lines,
        &[(&alpha, "working"), (&beta, "working"), (&gamma, "working")],
    );
    assert!(
        !says_stop_all(&lines),
        "after `hypr-computer resume`, stop-all is off: status must not say agents that \
         start are stopped: {lines:#?}"
    );
}

/// `resume alpha` while every agent is stopped resumes alpha alone; stop-all
/// stays on for the others and for agents that start.
#[test]
fn resuming_one_agent_during_stop_all_shows_only_it_working() {
    let world = World::start(Service::Up);
    let mut alpha = world.agent("alpha");
    let mut beta = world.agent("beta");
    alpha.assert_works();
    beta.assert_works();
    world.user_runs(&["stop"]);

    world.user_runs(&["resume", "alpha"]);
    alpha.assert_works();

    let lines = status(&world);
    assert_states(&lines, &[(&alpha, "working"), (&beta, "stopped")]);
}

#[test]
fn with_no_agent_status_says_no_agent_is_working_and_whether_stop_all_is_on() {
    let world = World::start(Service::Up);

    let lines = status(&world);
    assert_eq!(
        lines,
        vec![NO_AGENT.to_owned()],
        "with no agent, status must print just {NO_AGENT:?}"
    );

    world.user_runs(&["stop"]);
    let lines = status(&world);
    assert!(
        lines.iter().any(|l| l == NO_AGENT) && says_stop_all(&lines),
        "with no agent and stop-all on, status must print {NO_AGENT:?} and say agents that \
         start are stopped until `hypr-computer resume`: {lines:#?}"
    );
    assert_eq!(status(&world), lines, "status must change nothing");

    world.user_runs(&["resume"]);
    assert_eq!(
        status(&world),
        vec![NO_AGENT.to_owned()],
        "after resume, stop-all is off"
    );
}

#[test]
fn an_agent_that_has_gone_is_not_listed() {
    let world = World::start(Service::Up);
    let mut alpha = world.agent("alpha");
    let mut beta = world.agent("beta");
    alpha.assert_works();
    beta.assert_works();
    world.user_runs(&["stop", "alpha"]);

    alpha.exit();

    let end = Instant::now() + Duration::from_secs(15);
    let mut lines = status(&world);
    while lines.iter().any(|l| l.starts_with(&alpha.label())) {
        assert!(
            Instant::now() < end,
            "alpha exited, but status still lists it: {lines:#?}"
        );
        thread::sleep(Duration::from_millis(100));
        lines = status(&world);
    }
    assert_states(&lines, &[(&beta, "working")]);

    beta.exit();
    let end = Instant::now() + Duration::from_secs(15);
    while status(&world) != vec![NO_AGENT.to_owned()] {
        assert!(
            Instant::now() < end,
            "every agent exited, but status doesn't say {NO_AGENT:?}: {:#?}",
            status(&world)
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn status_takes_no_argument() {
    let world = World::start(Service::Up);
    let mut alpha = world.agent("alpha");
    alpha.assert_works();

    status(&world);
    for args in [
        &["status", "alpha"][..],
        &["status", "1"],
        &["status", "all"],
    ] {
        let ran = world.hypr_computer(args);
        assert!(
            !ran.success && ran.stderr.contains("usage"),
            "`hypr-computer {}` is not a command: it must fail with the usage: {}{}",
            args.join(" "),
            ran.stdout,
            ran.stderr
        );
    }
    alpha.assert_works();
}

#[test]
fn help_lists_status() {
    let env = support::Env::new();
    let ran = support::hypr_computer(&env, &["--help"]);
    assert!(ran.success, "`hypr-computer --help` failed: {}", ran.stderr);
    assert!(
        ran.stdout
            .lines()
            .any(|l| l.trim_start().starts_with("status ")),
        "`hypr-computer --help` must list `status`: {}",
        ran.stdout
    );
}
