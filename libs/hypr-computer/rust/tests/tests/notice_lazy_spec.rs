//! FORK PATCH: #1: an agent that connects, initialises and lists tools, but
//! never calls one, is invisible: it gets no session, no screen, no notice and
//! no "done" (OpenBot's health probes start agents like that every five
//! minutes). Its first tool call starts the session, and from then on the
//! notice is as specs/Notice.tla says.
#![forbid(unsafe_code)]

#[path = "../spec29/mod.rs"]
mod spec29;
#[path = "../support/mod.rs"]
mod support;

use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use spec29::{Service, World};

#[test]
fn an_agent_that_only_connects_and_lists_tools_gets_no_session_screen_or_notice() {
    let world = World::start(Service::Up);
    let mut probe = world.idle_agent("probe");
    let listed = probe.shim.request("tools/list", json!({}));
    assert!(
        listed["result"]["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty()),
        "tools/list must work without a session: {listed}"
    );
    probe.exit();
    thread::sleep(Duration::from_secs(1));

    // A real agent after it is session 1: the probe took no number.
    let mut alpha = world.agent("alpha");
    assert_eq!(alpha.session, 1);
    let (id, _) = world.notice_of(&alpha);
    alpha.exit();
    world.wait_for_replacement_of(id);

    let log = world.daemon.log();
    assert_eq!(log.matches("session 1 started").count(), 1, "{log}");
    assert!(!log.contains("session 2 started"), "{log}");
    let notifies = world.notifications().notifies();
    assert!(
        notifies.iter().all(|n| !n.text().contains("probe")),
        "the probe was announced: {notifies:#?}"
    );
    assert_eq!(
        notifies.len(),
        2,
        "only alpha's notice and its done: {notifies:#?}"
    );
}

#[test]
fn the_first_tool_call_starts_the_session_and_its_notice_and_the_end_shows_done() {
    let world = World::start(Service::Up);
    let mut alpha = world.idle_agent("alpha");
    alpha.shim.request("tools/list", json!({}));
    thread::sleep(Duration::from_secs(1));
    assert!(
        world.notifications().notifies().is_empty(),
        "an agent that has called no tool was announced"
    );
    assert!(!world.daemon.log().contains("started"));

    // Its first call is served at once, though its screen has to start.
    let shot = alpha
        .shim
        .request("tools/call", json!({"name": "screenshot", "arguments": {}}));
    assert!(
        shot.get("error").is_none() && shot["result"]["isError"] != json!(true),
        "the first call must be served: {shot}"
    );
    alpha.session = 1;
    let (id, notice) = world.notice_of(&alpha);
    assert!(
        notice.text().contains("alpha is testing (session 1)"),
        "{notice:?}"
    );

    alpha.exit();
    let done = world.wait_for_replacement_of(id);
    assert!(done.text().to_lowercase().contains("done"), "{done:?}");
}

#[test]
fn a_stopped_agents_first_call_is_told_so_without_waiting_for_its_screen() {
    let world = World::start(Service::Up);
    world.user_runs(&["stop"]);
    let mut alpha = world.idle_agent("alpha");
    let asked = Instant::now();
    let answer = alpha
        .shim
        .request("tools/call", json!({"name": "screenshot", "arguments": {}}));
    assert!(
        answer.to_string().contains("Stopped by the user"),
        "{answer}"
    );
    assert!(
        asked.elapsed() < Duration::from_secs(1),
        "the refusal waited: {:?}",
        asked.elapsed()
    );
}

#[test]
fn release_screen_with_no_session_opens_none() {
    let world = World::start(Service::Up);
    let mut probe = world.idle_agent("probe");
    let answer = probe.shim.request(
        "tools/call",
        json!({"name": "release_screen", "arguments": {}}),
    );
    assert!(
        answer.get("error").is_none() && answer["result"]["isError"] != json!(true),
        "{answer}"
    );
    probe.exit();
    thread::sleep(Duration::from_secs(1));
    assert!(!world.daemon.log().contains("started"));
    assert!(world.notifications().notifies().is_empty());
}
