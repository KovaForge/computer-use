//! Live (#36): every tool works end to end, for a real Claude Code.
//!
//! One Claude Code run calls each tool once, in order, on `hc-test-app`
//! (which logs every input it gets) and on a page of the test's web server;
//! each test then checks one tool's part of that run, so a broken tool
//! fails its own test. The run is made once, by the first test to need it.
//! See rust/tests/live/mod.rs for the world it runs in.
#![forbid(unsafe_code)]

#[path = "../live/mod.rs"]
mod live;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::Value;

use live::claude::steps;
use live::web::Request;
use live::{Live, Transcript, bin, wait_for_events};

const TYPED: &str = "live typing 36";

/// What the one run left to check.
struct Run {
    claude: Transcript,
    /// What the app logged.
    app: Vec<Value>,
    /// What the web server was asked for.
    web: Vec<Request>,
    page: String,
}

fn run() -> &'static Run {
    static RUN: OnceLock<Result<Run, String>> = OnceLock::new();
    let made = RUN.get_or_init(|| {
        catch_unwind(AssertUnwindSafe(make_run)).map_err(|e| {
            e.downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                .unwrap_or_default()
        })
    });
    match made {
        Ok(run) => run,
        Err(why) => panic!("the run of every tool failed, so this tool wasn't checked: {why}"),
    }
}

fn make_run() -> Run {
    let live = Live::start();
    let log = live.app_log();
    let app = bin("hc-test-app");
    let page = "tools-page";
    let url = live.web.url(page);
    let claude = live.run_claude(&steps(&[
        "screenshot".to_owned(),
        format!(
            "launch_app with app \"{}\" and args [\"--top\", \"3060c0\", \"--bottom\", \
             \"c08030\", \"--log\", \"{}\"]",
            app.display(),
            log.path().display()
        ),
        "move with x 100 and y 120".to_owned(),
        "click with x 200 and y 150".to_owned(),
        "scroll with x 300, y 300, direction \"down\" and amount 2".to_owned(),
        "drag with x1 400, y1 400, x2 600 and y2 500".to_owned(),
        format!("type with text \"{TYPED}\""),
        "key with keys \"ctrl+a\"".to_owned(),
        format!("open_url with url \"{url}\""),
        "screenshot".to_owned(),
    ]));
    // The app may still be writing what the last input did.
    let app = wait_for_events(&log, Duration::from_secs(2), |_| false);
    let web = live.web.requests();
    live.end();
    Run {
        claude,
        app,
        web,
        page: format!("/{page}"),
    }
}

fn of<'a>(events: &'a [Value], name: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["event"] == name).collect()
}

fn at(e: &Value, x: f64, y: f64) -> bool {
    let near = |v: &Value, want: f64| v.as_f64().is_some_and(|got| (got - want).abs() <= 1.5);
    near(&e["x"], x) && near(&e["y"], y)
}

fn button(e: &Value, state: &str) -> bool {
    e["event"] == "button" && e["button"] == "left" && e["state"] == state
}

#[track_caller]
fn called_ok(run: &Run, tool: &str) {
    let call = run.claude.only(tool);
    assert!(
        call.ok(),
        "{tool} failed for Claude Code: {}\n{}",
        call.text,
        run.claude.describe()
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn screenshot_gives_the_agent_a_picture_of_its_screen() {
    let run = run();
    let shots = run.claude.calls_of("screenshot");
    assert!(
        shots.len() == 2 && shots.iter().all(|c| c.ok() && c.images == 1),
        "each of the two screenshots must come back as one image:\n{}",
        run.claude.describe()
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn launch_app_starts_the_app_on_the_agents_screen() {
    let run = run();
    called_ok(run, "launch_app");
    assert!(
        !of(&run.app, "ready").is_empty(),
        "the app never came up on the screen: {:?}",
        run.app
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn move_moves_the_pointer_to_the_point_asked() {
    let run = run();
    called_ok(run, "move");
    let first_button = run.app.iter().position(|e| e["event"] == "button");
    let before = &run.app[..first_button.unwrap_or(run.app.len())];
    assert!(
        before
            .iter()
            .any(|e| (e["event"] == "motion" || e["event"] == "enter") && at(e, 100.0, 120.0)),
        "the pointer never reached (100, 120) before the click: {:?}",
        run.app
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn click_lands_where_the_agent_clicked() {
    let run = run();
    called_ok(run, "click");
    let down = run.app.iter().find(|e| button(e, "down"));
    let up = run.app.iter().find(|e| button(e, "up"));
    assert!(
        down.is_some_and(|e| at(e, 200.0, 150.0)) && up.is_some_and(|e| at(e, 200.0, 150.0)),
        "the first left press and release must be at (200, 150): {:?}",
        run.app
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn scroll_turns_the_wheel_over_the_app() {
    let run = run();
    called_ok(run, "scroll");
    let down: i64 = of(&run.app, "scroll")
        .iter()
        .filter(|e| e["axis"] == "vertical")
        .filter_map(|e| e["value120"].as_i64())
        .sum();
    assert!(
        down >= 2 * 120,
        "two notches down must reach the app as at least 240 (value120): {:?}",
        run.app
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn drag_presses_at_one_point_and_releases_at_the_other() {
    let run = run();
    called_ok(run, "drag");
    let downs: Vec<&Value> = run.app.iter().filter(|e| button(e, "down")).collect();
    let ups: Vec<&Value> = run.app.iter().filter(|e| button(e, "up")).collect();
    assert!(
        downs.iter().any(|e| at(e, 400.0, 400.0)) && ups.iter().any(|e| at(e, 600.0, 500.0)),
        "the drag must press at (400, 400) and release at (600, 500): {:?}",
        run.app
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn type_types_the_agents_text() {
    let run = run();
    called_ok(run, "type");
    let typed: String = of(&run.app, "key")
        .iter()
        .filter_map(|e| e["text"].as_str())
        .collect();
    assert!(
        typed.contains(TYPED),
        "the app must get {TYPED:?} as typed text; it got {typed:?}"
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn key_presses_the_combination() {
    let run = run();
    called_ok(run, "key");
    assert!(
        of(&run.app, "key").iter().any(|e| e["key"] == "ctrl+a"),
        "the app never got ctrl+a: {:?}",
        of(&run.app, "key")
    );
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn open_url_opens_the_page_in_the_agents_browser() {
    let run = run();
    called_ok(run, "open_url");
    assert!(
        run.web.iter().any(|r| r.path == run.page),
        "the browser never asked the web server for {}: {:?}",
        run.page,
        run.web
    );
    let call = run.claude.only("open_url");
    assert!(
        call.text.contains(&format!("hc live {}", run.page)),
        "open_url must say the page loaded, with its title: {}",
        call.text
    );
}
