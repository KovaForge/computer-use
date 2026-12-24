//! Live (#36), #31/#32: the limits `hypr-computer allow` sets hold for a
//! real Claude Code: read-only, allowed apps, and allowed sites (after
//! redirects too). Each refusal tells the agent to ask the user.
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
use live::{Call, Live, bin, wait_for_events};

#[track_caller]
fn refused(call: &Call, why: &str) {
    assert!(
        call.answered && call.is_error && call.text.contains("Refused") && call.text.contains(why),
        "{} {} must be refused, saying {why:?}; it got: {}",
        call.tool,
        call.input,
        call.text
    );
    assert!(
        call.text.contains("Ask the user"),
        "a refusal must tell the agent to ask the user: {}",
        call.text
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn read_only_lets_an_agent_look_but_not_click_type_or_start_anything() {
    let live = Live::start();
    live.user_runs(&["allow", "--read-only"]);
    let log = live.app_log();
    let claude = live.run_claude(&steps(&[
        "screenshot".to_owned(),
        "click with x 640 and y 400".to_owned(),
        "type with text \"hello\"".to_owned(),
        format!(
            "launch_app with app \"{}\" and args [\"--log\", \"{}\"]",
            bin("hc-test-app").display(),
            log.path().display()
        ),
        format!("open_url with url \"{}\"", live.web.url("read-only")),
    ]));
    let shot = claude.only("screenshot");
    assert!(
        shot.ok() && shot.images == 1,
        "read-only still lets the agent look: {}\n{}",
        shot.text,
        claude.describe()
    );
    for tool in ["click", "type", "launch_app", "open_url"] {
        refused(&claude.only(tool), "read-only");
    }
    let events = wait_for_events(&log, Duration::from_secs(1), |_| false);
    assert!(events.is_empty(), "the app started anyway: {events:?}");
    assert!(
        live.web.requests().is_empty(),
        "a page was opened anyway: {:?}",
        live.web.requests()
    );
    live.end();
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn an_app_limit_lets_an_agent_use_only_the_apps_named() {
    let live = Live::start();
    live.user_runs(&["allow", "hc-test-app"]);
    let log = live.app_log();
    let claude = live.run_claude(&steps(&[
        "launch_app with app \"foot\"".to_owned(),
        format!(
            "launch_app with app \"{}\" and args [\"--log\", \"{}\"]",
            bin("hc-test-app").display(),
            log.path().display()
        ),
        "click with x 640 and y 400".to_owned(),
        format!("open_url with url \"{}\"", live.web.url("apps-only")),
    ]));
    let launches = claude.calls_of("launch_app");
    assert_eq!(launches.len(), 2, "{}", claude.describe());
    refused(&launches[0], "foot");
    assert!(
        launches[1].ok(),
        "the app the user allowed must start: {}\n{}",
        launches[1].text,
        claude.describe()
    );
    let click = claude.only("click");
    assert!(
        click.ok(),
        "a click on the allowed app must work: {}",
        click.text
    );
    let events = wait_for_events(&log, Duration::from_secs(5), |e| {
        e.iter().any(|e| e["event"] == "button")
    });
    assert!(
        events.iter().any(|e| e["event"] == "button"),
        "the click never reached the allowed app: {events:?}"
    );
    refused(&claude.only("open_url"), "browser");
    assert!(live.web.requests().is_empty(), "{:?}", live.web.requests());
    live.end();
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn a_site_limit_keeps_the_agents_browser_to_the_sites_named_after_redirects_too() {
    let live = Live::start();
    live.user_runs(&["allow", "--sites", "127.0.0.1"]);
    let claude = live.run_claude(&steps(&[
        format!("open_url with url \"{}\"", live.web.url("allowed")),
        format!(
            "open_url with url \"{}\"",
            live.web.url_on("127.0.0.2", "not-allowed")
        ),
        format!(
            "open_url with url \"{}\"",
            live.web.url("redirect/127.0.0.2/after-redirect")
        ),
    ]));
    let opens = claude.calls_of("open_url");
    assert_eq!(opens.len(), 3, "{}", claude.describe());
    assert!(
        opens[0].ok(),
        "the allowed site must open: {}\n{}",
        opens[0].text,
        claude.describe()
    );
    refused(&opens[1], "127.0.0.2");
    refused(&opens[2], "127.0.0.2");
    let elsewhere: Vec<_> = live
        .web
        .requests()
        .into_iter()
        .filter(|r| r.host != "127.0.0.1")
        .collect();
    assert!(
        elsewhere.is_empty(),
        "the browser reached a site the user didn't allow: {elsewhere:?}"
    );
    assert!(
        !live.web.requests_for("/allowed").is_empty(),
        "the allowed page was never asked for: {:?}",
        live.web.requests()
    );
    live.end();
}
