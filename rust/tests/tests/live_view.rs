//! The user watches agents live: each session's screen is a window on the
//! user's desktop, on workspace 10. The desktop is a fake one: a compositor
//! for the views and a fake Hyprland that records what it is asked.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

use std::fs;
use std::os::unix::net::UnixListener;
use std::thread;
use std::time::{Duration, Instant};

use support::app::App;
use support::desktop::VIEW_APP_ID;
use support::hyprland::{Hyprland, PLACE_VIEWS, SHOW_VIEWS, SIGNATURE};
use support::{Daemon, Desktop, Env, Image, Shim, TIMEOUT, daemon_bin, hypr_computer};

const RED: [u8; 3] = [0xd0, 0x20, 0x20];
const BLUE: [u8; 3] = [0x20, 0x40, 0xd0];
const GREEN: [u8; 3] = [0x20, 0xc0, 0x40];

/// Waits until the desktop shows exactly `shot`, the agent's screenshot.
fn assert_desktop_shows(desktop: &mut Desktop, shot: &Image) {
    let end = Instant::now() + TIMEOUT;
    loop {
        let unlike = desktop.screenshot().pixels_unlike(shot);
        if unlike == 0 {
            return;
        }
        assert!(
            Instant::now() < end,
            "the desktop still shows something else: {unlike} pixels differ from the agent's screenshot"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// An agent whose screen is ready.
fn agent(env: &Env) -> Shim {
    let mut shim = Shim::start(env);
    shim.initialize();
    shim.screenshot();
    shim
}

/// Agents `first..=last`, called `agent-<n>`, each with its screen ready.
fn agents(env: &Env, first: u64, last: u64) -> Vec<Shim> {
    (first..=last)
        .map(|n| {
            let mut shim = Shim::start(env);
            shim.initialize_as(&format!("agent-{n}"));
            shim.screenshot();
            shim
        })
        .collect()
}

#[test]
fn an_agents_screen_opens_on_the_desktop_as_a_window_named_after_the_agent() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let _daemon = Daemon::start_on(&env, &desktop);
    let mut shim = Shim::start(&env);
    shim.initialize_as("claude-code");
    shim.screenshot(); // FORK PATCH: #1: its session starts with its first tool call

    let views = desktop.wait_for_views(1);
    assert_eq!(views[0].app_id, VIEW_APP_ID);
    assert_eq!(views[0].title, "claude-code (session 1)");
}

#[test]
fn the_view_waits_for_the_agent_to_say_its_name() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let _daemon = Daemon::start_on(&env, &desktop);
    let mut shim = Shim::start(&env);
    // FORK PATCH: #1: its session starts with its first tool call.
    thread::sleep(Duration::from_millis(300));
    assert_eq!(desktop.views(), []);

    shim.initialize_as("codex");
    shim.screenshot();
    assert_eq!(desktop.wait_for_views(1)[0].title, "codex (session 1)");
}

/// The `_meta` a client on MCP 2026-07-28 sends with every request, in place
/// of an `initialize` handshake; with its name if `name` is given.
fn inline_meta(name: Option<&str>) -> serde_json::Value {
    let mut meta = serde_json::json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    if let Some(name) = name {
        meta["io.modelcontextprotocol/clientInfo"] =
            serde_json::json!({"name": name, "version": "2"});
    }
    serde_json::json!({ "_meta": meta })
}

#[test]
fn an_agent_without_a_handshake_is_named_from_its_requests() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let _daemon = Daemon::start_on(&env, &desktop);
    let mut shim = Shim::start(&env);
    let tools = shim.request("tools/list", inline_meta(Some("claude-code")));
    assert!(tools.get("error").is_none(), "{tools}");
    // FORK PATCH: #1: its session starts with its first tool call.
    let mut call = inline_meta(Some("claude-code"));
    call["name"] = serde_json::json!("screenshot");
    call["arguments"] = serde_json::json!({});
    shim.request("tools/call", call);

    assert_eq!(
        desktop.wait_for_views(1)[0].title,
        "claude-code (session 1)"
    );
}

#[test]
fn an_agent_that_gives_no_name_is_shown_as_an_agent() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let _daemon = Daemon::start_on(&env, &desktop);
    let mut shim = Shim::start(&env);
    let tools = shim.request("tools/list", inline_meta(None));
    assert!(tools.get("error").is_none(), "{tools}");
    // FORK PATCH: #1: its session starts with its first tool call.
    let mut call = inline_meta(None);
    call["name"] = serde_json::json!("screenshot");
    call["arguments"] = serde_json::json!({});
    shim.request("tools/call", call);

    assert_eq!(desktop.wait_for_views(1)[0].title, "agent (session 1)");
}

#[test]
fn several_agents_views_are_on_the_desktop_at_once_each_showing_its_own_screen() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let _daemon = Daemon::start_on(&env, &desktop);
    let mut both = agents(&env, 1, 2);
    let _on_1 = App::paint(&env, 1, RED, RED);
    let _on_2 = App::paint(&env, 2, BLUE, BLUE);

    let titles: Vec<String> = desktop
        .wait_for_views(2)
        .into_iter()
        .map(|v| v.title)
        .collect();
    assert_eq!(titles, ["agent-1 (session 1)", "agent-2 (session 2)"]);
    // The fake desktop shows its newest window: agent 2's view.
    let shot = both[1].screenshot();
    assert_eq!(shot.pixel(640, 400), BLUE);
    assert_desktop_shows(&mut desktop, &shot);
    assert_eq!(both[0].screenshot().pixel(640, 400), RED);
}

#[test]
fn the_view_shows_what_a_screenshot_shows() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let _daemon = Daemon::start_on(&env, &desktop);
    let mut shim = agent(&env);
    desktop.wait_for_views(1);

    let _app = App::paint(&env, 1, RED, BLUE);
    let shot = shim.screenshot();
    assert_eq!(shot.pixel(0, 0), RED);
    assert_desktop_shows(&mut desktop, &shot);
}

#[test]
fn the_view_is_current_again_right_after_being_hidden() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let _daemon = Daemon::start_on(&env, &desktop);
    let mut shim = agent(&env);
    let first = App::paint(&env, 1, RED, BLUE);
    desktop.wait_for_views(1);
    assert_desktop_shows(&mut desktop, &shim.screenshot());

    // A window of the user's hides the view while the agent's screen changes.
    let cover = App::paint_on(&env, desktop.socket(), GREEN, GREEN);
    assert_eq!(desktop.screenshot().pixel(640, 400), GREEN);
    drop(first);
    let _second = App::paint(&env, 1, BLUE, RED);
    let shot = shim.screenshot();
    assert_eq!(shot.pixel(0, 0), BLUE);

    drop(cover);
    assert_desktop_shows(&mut desktop, &shot);
}

#[test]
fn the_view_opens_on_workspace_10_only_once_hyprland_will_keep_it_out_of_the_users_way() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    desktop.hyprland.hold();
    let _daemon = Daemon::start_on(&env, &desktop);
    let mut shim = Shim::start(&env);
    shim.initialize();
    shim.screenshot(); // FORK PATCH: #1: its session starts with its first tool call

    assert_eq!(desktop.hyprland.wait_for_view_requests(1), [PLACE_VIEWS]);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        desktop.views(),
        [],
        "the view opened before Hyprland placed it"
    );

    desktop.hyprland.release();
    desktop.wait_for_views(1);
    // Nothing else: the user's workspace and focus are left alone.
    assert_eq!(desktop.hyprland.view_requests(), [PLACE_VIEWS]);
}

#[test]
fn a_view_hyprland_refuses_to_place_never_opens() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    desktop.hyprland.answer_with("error: no such rule field");
    let daemon = Daemon::start_on(&env, &desktop);
    let mut shim = agent(&env);

    daemon.wait_for_log("session 1: no live view: Hyprland refused");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(desktop.views(), [], "it opened where Hyprland put it");
    assert_eq!(shim.screenshot().width, 1280);
}

#[test]
fn the_view_closes_when_its_session_ends() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let daemon = Daemon::start_on(&env, &desktop);
    let mut both = agents(&env, 1, 2);
    desktop.wait_for_views(2);

    both[0].kill();
    daemon.wait_for_log("session 1 ended");
    let left = desktop.wait_for_views(1);
    assert_eq!(left[0].title, "agent-2 (session 2)");
}

#[test]
fn off_hyprland_agents_still_work_and_watch_says_why_there_is_no_view() {
    let env = Env::new();
    let daemon = Daemon::start(&env);
    let mut shim = agent(&env);
    daemon.wait_for_log(
        "session 1: no live view: there is no desktop to show it on: WAYLAND_DISPLAY isn't set",
    );
    assert_eq!(shim.screenshot().width, 1280);

    let watch = hypr_computer(&env, &["watch"]);
    assert!(!watch.success);
    assert_eq!(
        watch.stderr,
        "No agent's screen can be shown: there is no desktop to show it on: \
         WAYLAND_DISPLAY isn't set.\n"
    );
}

#[test]
fn a_desktop_that_never_answers_costs_the_agent_nothing() {
    let env = Env::new();
    let dir = env.path("stuck");
    fs::create_dir(&dir).unwrap();
    // Takes connections and never reads them, like a desktop that hangs.
    let _stuck = UnixListener::bind(dir.join("wayland-0")).unwrap();
    let _hyprland = Hyprland::start(&dir);
    let mut cmd = env.command(&daemon_bin());
    cmd.env("WAYLAND_DISPLAY", dir.join("wayland-0"))
        .env("HYPRLAND_INSTANCE_SIGNATURE", SIGNATURE);
    let daemon = Daemon::spawn(&env, cmd, "daemon.log");
    let mut shim = agent(&env);

    let log = daemon.wait_for_log("session 1: no live view");
    assert!(log.contains("didn't answer within 2s"), "{log}");
    assert_eq!(shim.screenshot().width, 1280);
    assert!(
        !daemon.log().contains("session 1 ended"),
        "{}",
        daemon.log()
    );
}

#[test]
fn a_fifth_agents_view_is_refused_naming_the_limit_and_its_session_still_works() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let daemon = Daemon::start_on(&env, &desktop);
    let _four = agents(&env, 1, 4);
    let titles: Vec<String> = desktop
        .wait_for_views(4)
        .into_iter()
        .map(|v| v.title)
        .collect();
    assert_eq!(
        titles,
        [1, 2, 3, 4].map(|n| format!("agent-{n} (session {n})"))
    );

    let mut fifth = agents(&env, 5, 5).remove(0);
    daemon.wait_for_log(
        "session 5: no live view: at most 4 agents are shown at once; \
         it gets one when another agent's session ends",
    );
    assert_eq!(fifth.screenshot().width, 1280);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(desktop.views().len(), 4);

    let watch = hypr_computer(&env, &["watch"]);
    assert!(watch.success, "{}", watch.stderr);
    assert!(
        watch.stdout.ends_with(
            " on workspace 10. 1 more agent isn't shown: at most 4 are shown at once.\n"
        ),
        "{}",
        watch.stdout
    );
}

#[test]
fn when_a_shown_agents_session_ends_the_longest_waiting_agent_is_shown() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let daemon = Daemon::start_on(&env, &desktop);
    let mut four = agents(&env, 1, 4);
    desktop.wait_for_views(4);
    let _waiting = agents(&env, 5, 6);
    daemon.wait_for_log("session 6: no live view");

    four[1].kill();
    daemon.wait_for_log("session 2 ended");
    thread::sleep(Duration::from_millis(300));
    let titles: Vec<String> = desktop
        .wait_for_views(4)
        .into_iter()
        .map(|v| v.title)
        .collect();
    assert_eq!(
        titles,
        [1, 3, 4, 5].map(|n| format!("agent-{n} (session {n})"))
    );
}

#[test]
fn hypr_computer_watch_takes_the_user_to_the_views_and_says_whose_they_are() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let _daemon = Daemon::start_on(&env, &desktop);
    let _two = agents(&env, 1, 2);
    desktop.wait_for_views(2);

    let watch = hypr_computer(&env, &["watch"]);
    assert!(watch.success, "{}{}", watch.stdout, watch.stderr);
    assert_eq!(
        watch.stdout,
        "Showing agent-1 (session 1) and agent-2 (session 2) on workspace 10.\n"
    );
    // One rule per view as it opened, the rule again as watch reopens any
    // view the desktop lost, then the switch to workspace 10.
    assert_eq!(
        desktop.hyprland.view_requests(),
        [PLACE_VIEWS, PLACE_VIEWS, PLACE_VIEWS, SHOW_VIEWS]
    );
}

#[test]
fn watch_with_no_agent_working_says_so_and_leaves_the_desktop_alone() {
    let env = Env::new();
    let without_daemon = hypr_computer(&env, &["watch"]);
    assert!(!without_daemon.success);
    assert_eq!(
        without_daemon.stderr,
        "No agent is working: hypr-computer's daemon isn't running.\n"
    );

    let desktop = Desktop::start(&env);
    let _daemon = Daemon::start_on(&env, &desktop);
    let watch = hypr_computer(&env, &["watch"]);
    assert!(!watch.success);
    assert_eq!(
        watch.stderr,
        "No agent is working, so there is nothing to watch.\n"
    );
    assert_eq!(desktop.hyprland.requests(), Vec::<String>::new());
}

#[test]
fn watch_reopens_the_views_the_desktop_lost() {
    let env = Env::new();
    let mut desktop = Desktop::start(&env);
    let daemon = Daemon::start_on(&env, &desktop);
    let _two = agents(&env, 1, 2);
    desktop.wait_for_views(2);

    desktop.restart();
    let end = Instant::now() + TIMEOUT;
    while daemon.log().matches("the live view closed").count() < 2 {
        assert!(Instant::now() < end, "{}", daemon.log());
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(desktop.views(), []);

    let watch = hypr_computer(&env, &["watch"]);
    assert!(watch.success, "{}", watch.stderr);
    let titles: Vec<String> = desktop
        .wait_for_views(2)
        .into_iter()
        .map(|v| v.title)
        .collect();
    assert_eq!(titles, ["agent-1 (session 1)", "agent-2 (session 2)"]);
}
