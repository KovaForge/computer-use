//! #195: `run_workflow` replays each step as a call of its own through the
//! guard (admission, stop, take-over, the limits, read-only, the action log,
//! the recording), with its inputs filled in; a run that works ends with
//! "done" and a screenshot, one whose step fails stops there with a
//! screenshot. Written from the spec alone; spec195/ says what interface it
//! assumes (its fake session and screen are spec195/fake.rs).
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec195/mod.rs"]
mod spec195;

use std::time::Duration;

use domain::limits::{Refusal as LimitRefusal, normalize_site};
use ports::{Action, Button, Point};
use serde_json::{Map, Value, json};
use spec194::image_file;
use spec195::fake::{Did, Event, FAILING_X, Limits, STOPPED, Session, picture_reference};
use spec195::{Step, document, done, files, stopped_at, substitute};
use tools::{CallError, Content, Outcome, ToolOutput};

/// The tools that take `screenshot` (#178's `SHOT_TOOLS`).
const SHOT_TOOLS: [&str; 7] = ["click", "move", "type", "key", "scroll", "drag", "open_url"];

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("an object")
}

fn texts(out: &ToolOutput) -> Vec<&str> {
    out.content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.as_str()),
            Content::Image(_) => None,
        })
        .collect()
}

/// The result of a call that must not be a protocol error.
#[track_caller]
fn answer(out: Result<ToolOutput, CallError>) -> ToolOutput {
    out.unwrap_or_else(|e| panic!("a result, not {e}"))
}

/// A run that worked: `done(n)`, then the screen's picture now, and nothing
/// else.
#[track_caller]
fn assert_done(s: &Session, out: &ToolOutput, n: usize) {
    assert!(!out.is_error, "{out:?}");
    assert_eq!(out.content.len(), 2, "{out:?}");
    assert_eq!(out.content[0], Content::Text(done(n)));
    match &out.content[1] {
        Content::Image(png) => assert_eq!(png.0, s.screen.current_png(), "the screen as it is"),
        other => panic!("a screenshot, not {other:?}"),
    }
}

/// A run stopped: `first` as its first text, then the content of a
/// screenshot, which `image` says is a picture (or else a text that says
/// why there's none).
#[track_caller]
fn assert_stopped(out: &ToolOutput, first: &str, image: bool) {
    assert!(out.is_error, "{out:?}");
    assert_eq!(out.content[0], Content::Text(first.to_owned()), "{out:?}");
    assert_eq!(out.content.len(), 2, "{out:?}");
    assert_eq!(
        matches!(out.content[1], Content::Image(_)),
        image,
        "{out:?}"
    );
}

fn key(keys: &str) -> Did {
    Did::Act(Action::Key(keys.to_owned()))
}

fn typed(text: &str) -> Did {
    Did::Act(Action::Type(text.to_owned()))
}

/// The steps of the sign-in example: open a page, click, type the user,
/// Tab, type the password, Return.
fn sign_in() -> Vec<Step<'static>> {
    vec![
        ("open_url", json!({"url": {"input": "url_1"}}), None),
        ("click", json!({"x": 40, "y": 30}), Some((8, 0))),
        ("type", json!({"text": {"input": "text_1"}}), None),
        ("key", json!({"keys": "Tab"}), None),
        ("type", json!({"text": {"input": "secret_1"}}), None),
        ("key", json!({"keys": "Return"}), None),
    ]
}

/// The click's reference shows picture 1, what the screen shows after the
/// page opens, so #196's check finds it matches.
fn save_sign_in(s: &Session) {
    let doc = document(
        "sign-in",
        &[("url_1", "url"), ("text_1", "text"), ("secret_1", "secret")],
        &sign_in(),
    );
    s.put(
        "sign-in",
        files(&doc, vec![(image_file(2), picture_reference(1))]),
    );
}

fn sign_in_inputs() -> Value {
    json!({"url_1": "https://example.com/login", "text_1": "ada", "secret_1": "hunter2"})
}

/// A workflow `name` of these steps, with no inputs and no references.
fn save_steps(s: &Session, name: &str, steps: &[(&str, Value)]) {
    let steps: Vec<_> = steps
        .iter()
        .map(|(tool, args)| (*tool, args.clone(), None))
        .collect();
    s.put(name, files(&document(name, &[], &steps), vec![]));
}

#[tokio::test]
async fn each_step_runs_with_its_inputs_filled_in() {
    let s = Session::new();
    save_sign_in(&s);
    let out = answer(s.run("sign-in", sign_in_inputs()).await);
    assert_done(&s, &out, 6);
    assert_eq!(
        s.screen.done(),
        [
            Did::Open("https://example.com/login".to_owned()),
            Did::Act(Action::Click {
                at: Point { x: 40, y: 30 },
                button: Button::Left,
                count: 1,
            }),
            typed("ada"),
            key("Tab"),
            typed("hunter2"),
            key("Return"),
        ]
    );
}

#[tokio::test]
async fn each_step_is_a_call_of_its_own_in_the_log() {
    let s = Session::new();
    save_sign_in(&s);
    answer(s.run("sign-in", sign_in_inputs()).await);
    assert_eq!(
        s.logged_tools(),
        [
            "open_url",
            "click",
            "type",
            "key",
            "type",
            "key",
            "screenshot",
            "run_workflow"
        ]
    );
    let logged = s.logged();
    assert!(logged.iter().all(|l| l.result == Outcome::Ok), "{logged:?}");
    // Each step with its own tool's redaction, and no picture: no step adds
    // a screenshot. The last screenshot is the one picture.
    assert_eq!(
        logged[2].arguments,
        Some(object(
            json!({"text": {"characters": 3}, "screenshot": false})
        ))
    );
    assert_eq!(
        logged[4].arguments,
        Some(object(
            json!({"text": {"characters": 7}, "screenshot": false})
        ))
    );
    assert_eq!(
        logged[0].arguments,
        Some(object(
            json!({"url": "https://example.com", "screenshot": false})
        ))
    );
    let pictures: Vec<&str> = logged
        .iter()
        .filter(|l| l.picture)
        .map(|l| l.tool.as_str())
        .collect();
    assert_eq!(pictures, ["screenshot", "run_workflow"]);
}

#[tokio::test]
async fn replayed_steps_are_recorded_with_what_they_were_given() {
    let s = Session::new();
    save_sign_in(&s);
    let inputs = object(sign_in_inputs());
    answer(s.run("sign-in", Value::Object(inputs.clone())).await);
    let steps = s.recording.steps();
    let want: Vec<(String, Map<String, Value>)> = sign_in()
        .into_iter()
        .map(|(tool, args, _)| {
            let mut args = substitute(&object(args), &inputs);
            if SHOT_TOOLS.contains(&tool) {
                args.insert("screenshot".to_owned(), json!(false));
            }
            (tool.to_owned(), args)
        })
        .collect();
    let got: Vec<(String, Map<String, Value>)> = steps
        .iter()
        .map(|st| (st.tool.clone(), st.arguments.clone()))
        .collect();
    assert_eq!(got, want, "the six steps, and not run_workflow itself");
    assert_eq!(
        steps.iter().map(|st| st.number).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6]
    );
    assert!(steps[1].reference.is_some(), "the click's own reference");
}

#[tokio::test]
async fn one_step_is_done_in_the_singular() {
    let s = Session::new();
    save_steps(&s, "one", &[("move", json!({"x": 5, "y": 6}))]);
    let out = answer(s.call("run_workflow", json!({"name": "one"})).await);
    assert_done(&s, &out, 1);
    assert_eq!(
        s.screen.done(),
        [Did::Act(Action::Move(Point { x: 5, y: 6 }))]
    );
}

#[tokio::test]
async fn a_step_that_fails_stops_the_run_with_a_screenshot() {
    // What a failing click says, called on its own.
    let alone = Session::new();
    let said = answer(
        alone
            .call(
                "click",
                json!({"x": FAILING_X, "y": 10, "screenshot": false}),
            )
            .await,
    );
    assert!(said.is_error, "{said:?}");
    let why = texts(&said).join(" ");

    let s = Session::new();
    save_steps(
        &s,
        "w",
        &[
            ("key", json!({"keys": "a"})),
            ("click", json!({"x": FAILING_X, "y": 10})),
            ("key", json!({"keys": "b"})),
        ],
    );
    let out = answer(s.call("run_workflow", json!({"name": "w"})).await);
    assert_stopped(&out, &stopped_at("w", 2, 3, "click", &why), true);
    assert_eq!(s.screen.done(), [key("a")], "step 3 never runs");
    match &out.content[1] {
        Content::Image(png) => assert_eq!(png.0, s.screen.current_png()),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        s.logged_tools(),
        ["key", "click", "screenshot", "run_workflow"]
    );
    let logged = s.logged();
    assert_eq!(logged[1].result, Outcome::Error);
    assert_eq!(logged[3].result, Outcome::Error);
    let recorded: Vec<String> = s.recording.steps().into_iter().map(|st| st.tool).collect();
    assert_eq!(recorded, ["key"]);
}

#[tokio::test]
async fn a_step_with_bad_arguments_stops_the_run_with_their_error() {
    let alone = Session::new();
    let err = alone
        .call("key", json!({"keys": 5, "screenshot": false}))
        .await
        .expect_err("bad arguments");

    let s = Session::new();
    save_steps(
        &s,
        "w",
        &[("key", json!({"keys": "a"})), ("key", json!({"keys": 5}))],
    );
    let out = answer(s.call("run_workflow", json!({"name": "w"})).await);
    assert_stopped(&out, &stopped_at("w", 2, 2, "key", &err.to_string()), true);
    assert_eq!(s.screen.done(), [key("a")]);
    assert_eq!(s.logged()[1].result, Outcome::Invalid);
}

#[tokio::test]
async fn read_only_refuses_every_step_but_shows_the_screen() {
    let s = Session::new();
    s.set_limits(Limits::ReadOnly);
    save_steps(
        &s,
        "w",
        &[("key", json!({"keys": "a"})), ("key", json!({"keys": "b"}))],
    );
    let out = answer(s.call("run_workflow", json!({"name": "w"})).await);
    let why = LimitRefusal::ReadOnly.to_string();
    assert_stopped(&out, &stopped_at("w", 1, 2, "key", &why), true);
    assert!(s.screen.done().is_empty(), "{:?}", s.screen.done());
    assert_eq!(s.logged_tools(), ["key", "screenshot", "run_workflow"]);
    assert_eq!(s.logged()[0].result, Outcome::Error);
    assert!(s.recording.steps().is_empty());
}

#[tokio::test]
async fn the_users_limits_check_each_step_with_its_input() {
    let s = Session::new();
    s.set_limits(Limits::Sites(vec!["example.com".to_owned()]));
    let doc = document(
        "w",
        &[("url_1", "url")],
        &[
            ("key", json!({"keys": "a"}), None),
            ("open_url", json!({"url": {"input": "url_1"}}), None),
            ("key", json!({"keys": "b"}), None),
        ],
    );
    s.put("w", files(&doc, vec![]));

    let out = answer(s.run("w", json!({"url_1": "https://example.com/a"})).await);
    assert_done(&s, &out, 3);

    let s2 = Session::new();
    s2.set_limits(Limits::Sites(vec!["example.com".to_owned()]));
    s2.put("w", files(&doc, vec![]));
    let url = "https://other.test/a";
    let out = answer(s2.run("w", json!({"url_1": url})).await);
    let host = normalize_site(url).expect("a host");
    let why = LimitRefusal::Site { host }.to_string();
    assert_stopped(&out, &stopped_at("w", 2, 3, "open_url", &why), true);
    assert_eq!(s2.screen.done(), [key("a")]);
    assert_eq!(
        s2.logged_tools(),
        ["key", "open_url", "screenshot", "run_workflow"]
    );
    assert_eq!(s2.logged()[1].result, Outcome::Error);
}

#[tokio::test]
async fn the_users_stop_ends_the_run_at_the_step_it_refuses() {
    let s = Session::new();
    save_steps(
        &s,
        "w",
        &[
            ("key", json!({"keys": "a"})),
            ("key", json!({"keys": "b"})),
            ("key", json!({"keys": "c"})),
        ],
    );
    // Admission 1 is run_workflow's own, 2 step 1's, 3 step 2's.
    s.stop_from(3);
    let out = answer(s.call("run_workflow", json!({"name": "w"})).await);
    assert!(out.is_error, "{out:?}");
    assert_eq!(
        out.content[0],
        Content::Text(stopped_at("w", 2, 3, "key", STOPPED))
    );
    assert_eq!(s.screen.done(), [key("a")]);
    let logged = s.logged();
    assert_eq!(s.logged_tools()[..2], ["key", "key"]);
    assert_eq!(logged[1].result, Outcome::Stopped);
    let run = logged.last().unwrap();
    assert_eq!(run.tool, "run_workflow");
    assert_eq!(run.result, Outcome::Stopped);
}

#[tokio::test]
async fn a_stop_before_the_call_runs_nothing() {
    let s = Session::new();
    save_steps(&s, "w", &[("key", json!({"keys": "a"}))]);
    s.stop_from(1);
    let out = answer(s.call("run_workflow", json!({"name": "w"})).await);
    assert!(out.is_error);
    assert_eq!(texts(&out), [STOPPED]);
    assert!(s.screen.events().is_empty());
    assert_eq!(s.logged_tools(), ["run_workflow"]);
    assert_eq!(s.logged()[0].result, Outcome::Stopped);
}

#[tokio::test]
async fn a_take_over_holds_the_next_step_until_handed_back() {
    let s = Session::new();
    save_steps(
        &s,
        "w",
        &[("key", json!({"keys": "a"})), ("key", json!({"keys": "b"}))],
    );
    // The user takes over while step 1 runs: step 2 (admission 3) waits.
    s.hold_at(3);
    let user = async {
        while s.admissions() < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(s.screen.done(), [key("a")], "step 2 waits for the user");
        s.release();
    };
    let (out, ()) = tokio::join!(s.call("run_workflow", json!({"name": "w"})), user);
    let out = answer(out);
    assert_done(&s, &out, 2);
    assert_eq!(s.screen.done(), [key("a"), key("b")], "each step once");
}

#[tokio::test]
async fn the_call_ends_its_own_turn_before_the_first_step() {
    let s = Session::new();
    save_steps(
        &s,
        "w",
        &[
            ("key", json!({"keys": "a"})),
            ("key", json!({"keys": "b"})),
            ("key", json!({"keys": "c"})),
        ],
    );
    answer(s.call("run_workflow", json!({"name": "w"})).await);
    // Its own before the first step, each step's, the screenshot's, and its
    // own at the end.
    assert_eq!(s.screen.end_calls(), 1 + 3 + 1 + 1);
}

#[tokio::test]
async fn a_step_whose_reference_matches_runs_after_one_look() {
    let s = Session::new();
    let doc = document(
        "w",
        &[],
        &[
            ("click", json!({"x": 40, "y": 30}), Some((8, 0))),
            (
                "scroll",
                json!({"x": 40, "y": 30, "direction": "down", "amount": 1}),
                Some((8, 0)),
            ),
        ],
    );
    s.put(
        "w",
        files(
            &doc,
            vec![
                (image_file(1), picture_reference(0)),
                (image_file(2), picture_reference(1)),
            ],
        ),
    );
    let out = answer(s.call("run_workflow", json!({"name": "w"})).await);
    assert_done(&s, &out, 2);
    // #196's check looks once and matches; then the recording's own look
    // (#193), taken just before the click acts.
    let looks = s.screen.looks_between();
    assert_eq!(looks[0], 2, "{:?}", s.screen.events());
    assert!(matches!(s.screen.events()[2], Event::Did(_)));
}
