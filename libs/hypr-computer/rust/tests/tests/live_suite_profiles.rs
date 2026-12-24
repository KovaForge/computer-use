//! Live (#36), #33: a saved browser profile keeps what a real Claude Code
//! signed in to for the next session that names it, and a session that
//! names none starts fresh.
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
use live::{Live, token, wait_until};

/// Waits until session `n` has ended: its screen, and its browser, gone.
fn ended(live: &Live, n: u64) {
    let screen = live.runtime_dir().join(format!("hypr-computer/screen-{n}"));
    assert!(
        wait_until(Duration::from_secs(30), || !screen.exists()),
        "session {n}'s screen is still there after its agent ended\n{}",
        live.report()
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn a_saved_profile_keeps_a_login_for_the_next_session_that_names_it() {
    let live = Live::start();
    let said = live.user_runs(&["profile", "new", "live36"]);
    assert!(
        said.contains("live36"),
        "`profile new` must name it: {said}"
    );
    let cookie = token("login");

    let open = |path: &str, profile: Option<&str>| {
        let with = profile.map_or(String::new(), |p| format!(" and profile \"{p}\""));
        let claude = live.run_claude(&steps(&[format!(
            "open_url with url \"{}\"{with}",
            live.web.url(path)
        )]));
        let call = claude.only("open_url");
        assert!(
            call.ok(),
            "open_url failed: {}\n{}",
            call.text,
            claude.describe()
        );
    };

    open(&format!("set/{cookie}"), Some("live36"));
    ended(&live, 1);
    open("show-saved", Some("live36"));
    ended(&live, 2);
    open("show-fresh", None);

    let saved = live.web.requests_for("/show-saved");
    assert!(
        !saved.is_empty() && saved.iter().all(|r| r.cookie.contains(&cookie)),
        "the next session on the profile must have its login: {saved:?}"
    );
    let fresh = live.web.requests_for("/show-fresh");
    assert!(
        !fresh.is_empty() && fresh.iter().all(|r| !r.cookie.contains(&cookie)),
        "a session with no profile must start fresh: {fresh:?}"
    );
    live.end();
}
