//! Live (#36), #27: a real Claude Code's live view opens on the test's
//! desktop (a host compositor and a fake Hyprland, never the machine's
//! own), labelled with the agent, on workspace 10, and leaves the user's
//! windows, workspace and focus as they were; it goes when the agent ends.
//! See rust/tests/live/mod.rs for the world it runs in.
#![forbid(unsafe_code)]

#[path = "../live/mod.rs"]
mod live;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::time::Duration;

use live::{Live, wait_until};
use view_support::{USER_WINDOW, USER_WORKSPACE, VIEWS_WORKSPACE};

const LOOK: &str = "You are checking a tool server, hypr-computer, that drives a screen of \
    your own (never the user's). Use only its tools. Call its screenshot tool 5 times, one call \
    at a time. If a call says the screen is still starting, call it again. Then reply with the \
    word DONE.";

/// The user's side of the desktop: which workspace they see, what has
/// their focus, and their windows.
fn users_desktop(live: &Live) -> (String, Option<String>, Vec<(String, String)>) {
    let world = live.desk.hypr.world();
    let windows = world
        .windows
        .iter()
        .filter(|w| w.class != "hypr-computer-view")
        .map(|w| (w.address.clone(), w.workspace.clone()))
        .collect();
    (
        world.shown_workspace.clone(),
        world.focused.clone(),
        windows,
    )
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn the_live_view_opens_on_workspace_10_and_leaves_the_users_desktop_alone() {
    let live = Live::start();
    let before = users_desktop(&live);
    assert_eq!(
        (before.0.as_str(), before.1.as_deref()),
        (USER_WORKSPACE, Some(USER_WINDOW))
    );
    let mut claude = live.claude(LOOK);
    let title = "claude-code (session 1)";
    let mut view = None;
    assert!(
        wait_until(Duration::from_secs(90), || {
            view = live
                .desk
                .mapped_views()
                .into_iter()
                .find(|v| v.title.contains(title));
            view.is_some()
        }),
        "the agent's live view never opened, titled {title:?}\n{}",
        live.report()
    );
    let address = view.unwrap().address.unwrap();
    assert_eq!(
        live.desk.hypr.world().find(&address).map(|w| w.workspace),
        Some(VIEWS_WORKSPACE.to_owned()),
        "the view must be on workspace {VIEWS_WORKSPACE}\n{}",
        live.report()
    );
    claude.wait_until("a screenshot", Duration::from_secs(90), |t| {
        t.calls_of("screenshot").iter().any(|c| c.ok())
    });
    assert_eq!(
        users_desktop(&live),
        before,
        "the agent's view moved the user's windows, workspace or focus\n{}",
        live.report()
    );
    claude.finish();
    assert!(
        wait_until(Duration::from_secs(20), || live
            .desk
            .mapped_views()
            .is_empty()),
        "the view stayed after the agent ended: {:?}",
        live.desk.mapped_views()
    );
    let world = live.desk.hypr.world();
    assert!(
        world.workspace_changes.is_empty() && world.focus_changes.is_empty(),
        "the user's workspace or focus changed: {:?} {:?}",
        world.workspace_changes,
        world.focus_changes
    );
    drop(world);
    assert_eq!(users_desktop(&live), before);
    live.end();
}
