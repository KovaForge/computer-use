//! #196: before each step with a reference, `run_workflow` compares the area
//! around the target with the reference image. A match costs one look; a
//! mismatch waits, looks once more, and if it still differs stops the run at
//! that step, with why and a screenshot, before the step runs. Written from
//! the spec alone; spec196/ says what interface it assumes, spec195/fake.rs
//! is the fake session and screen.
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec195/mod.rs"]
mod spec195;
#[path = "../spec196/mod.rs"]
mod spec196;

use std::time::Duration;

use ports::Action;
use serde_json::json;
use spec194::image_file;
use spec195::fake::{Did, Event, SHORT, Session, picture_colour, picture_reference, picture_rgb};
use spec195::{Step, document, done, files, stopped_at};
use spec196::{CENTRE_PIXELS, MARGIN, MOST_DIFFERING, SIDE, differs, retry_wait, rgba_png};
use tools::{CallError, Content, Outcome, ToolOutput};

/// The result of a call that must not be a protocol error.
#[track_caller]
fn answer(out: Result<ToolOutput, CallError>) -> ToolOutput {
    out.unwrap_or_else(|e| panic!("a result, not {e}"))
}

fn key(keys: &str) -> Did {
    Did::Act(Action::Key(keys.to_owned()))
}

fn click() -> Step<'static> {
    ("click", json!({"x": 40, "y": 30}), Some((8, 0)))
}

fn press(keys: &str) -> Step<'static> {
    ("key", json!({"keys": keys}), None)
}

/// Saves workflow "w" of `steps`, each reference's image from `images`
/// (step number, PNG).
fn save(s: &Session, steps: &[Step], images: Vec<(usize, Vec<u8>)>) {
    let images = images
        .into_iter()
        .map(|(i, png)| (image_file(i), png))
        .collect();
    s.put("w", files(&document("w", &[], steps), images));
}

async fn run(s: &Session) -> ToolOutput {
    answer(s.call("run_workflow", json!({"name": "w"})).await)
}

/// A run stopped: `first` as its only text, then the screen as it is now.
#[track_caller]
fn assert_stopped(s: &Session, out: &ToolOutput, first: &str) {
    assert!(out.is_error, "{out:?}");
    assert_eq!(out.content.len(), 2, "{out:?}");
    assert_eq!(out.content[0], Content::Text(first.to_owned()));
    match &out.content[1] {
        Content::Image(png) => assert_eq!(png.0, s.screen.current_png(), "the screen as it is"),
        other => panic!("a screenshot, not {other:?}"),
    }
}

#[track_caller]
fn assert_done(out: &ToolOutput, n: usize) {
    assert!(!out.is_error, "{out:?}");
    assert_eq!(out.content[0], Content::Text(done(n)), "{out:?}");
}

/// Picture `n`'s colour as a 64×64 reference, with the first `changed`
/// pixels of its centre (every fifth) another colour.
fn reference_with(n: u32, changed: usize) -> Vec<u8> {
    let [r, g, b] = picture_colour(n);
    let mut rgba = [r, g, b, 255].repeat(SIDE * SIDE);
    let centre = (MARGIN..MARGIN + 60).flat_map(|y| (MARGIN..MARGIN + 60).map(move |x| (x, y)));
    for (x, y) in centre.step_by(5).take(changed) {
        rgba[(y * SIDE + x) * 4] ^= 0x80;
    }
    rgba_png(&rgba)
}

#[tokio::test]
async fn a_step_whose_area_matches_runs_after_one_look() {
    let s = Session::new();
    save(&s, &[click()], vec![(1, picture_reference(0))]);
    let out = run(&s).await;
    assert_done(&out, 1);
    // The check's one look, no retry, then the recording's own (#193).
    assert_eq!(
        s.screen.events()[..3],
        [
            Event::Look,
            Event::Look,
            Event::Did(s.screen.done()[0].clone())
        ]
    );
    assert_eq!(s.logged_tools(), ["click", "screenshot", "run_workflow"]);
}

#[tokio::test]
async fn a_match_does_not_wait() {
    let s = Session::new();
    save(&s, &[click()], vec![(1, picture_reference(0))]);
    assert_done(&run(&s).await, 1);
    let timeline = s.screen.timeline();
    // The check's look, the recording's, then the click: no wait between.
    assert!(matches!(timeline[2].0, Event::Did(_)), "{timeline:?}");
    let took = timeline[2].1.duration_since(timeline[0].1);
    assert!(
        took < retry_wait(SHORT.interval),
        "a match goes straight on, not after {took:?}"
    );
}

#[tokio::test]
async fn a_mismatch_on_step_1_runs_nothing() {
    let s = Session::new();
    save(&s, &[click(), press("a")], vec![(1, picture_reference(9))]);
    let out = run(&s).await;
    assert_stopped(
        &s,
        &out,
        &stopped_at("w", 1, 2, "click", &differs(CENTRE_PIXELS)),
    );
    assert!(s.screen.done().is_empty(), "no step reached the screen");
    assert_eq!(s.logged_tools(), ["screenshot", "run_workflow"]);
    let logged = s.logged();
    assert_eq!(logged[1].result, Outcome::Error);
    assert!(s.recording.steps().is_empty(), "nothing recorded");
    // The check's two looks, then the screenshot the run ends with.
    assert_eq!(s.screen.looks_between(), [3]);
}

#[tokio::test]
async fn one_retry_then_stop_at_the_step_with_a_screenshot() {
    let s = Session::new();
    save(
        &s,
        &[press("a"), click(), press("b")],
        vec![(2, picture_reference(7))],
    );
    let out = run(&s).await;
    assert_stopped(
        &s,
        &out,
        &stopped_at("w", 2, 3, "click", &differs(CENTRE_PIXELS)),
    );
    assert_eq!(
        s.screen.done(),
        [key("a")],
        "the click and step 3 never run"
    );
    assert_eq!(s.logged_tools(), ["key", "screenshot", "run_workflow"]);
    let recorded: Vec<String> = s.recording.steps().into_iter().map(|st| st.tool).collect();
    assert_eq!(recorded, ["key"]);
    // After "a": the settle's two looks, the check's two (one retry, no
    // more), then the screenshot the run ends with.
    assert_eq!(s.screen.looks_between(), [0, 2 + 2 + 1]);
    // The retry waits before it looks again.
    let looks: Vec<_> = s
        .screen
        .timeline()
        .into_iter()
        .filter(|(e, _)| *e == Event::Look)
        .map(|(_, t)| t)
        .collect();
    let wait = looks[3].duration_since(looks[2]);
    assert!(
        wait >= retry_wait(SHORT.interval),
        "waited {wait:?} between the check's looks"
    );
    assert!(wait < Duration::from_secs(2), "waited {wait:?}");
}

#[tokio::test]
async fn a_mismatch_that_clears_on_the_retry_runs_the_step() {
    let s = Session::new();
    save(&s, &[click()], vec![(1, picture_reference(7))]);
    // The first look shows picture 0; by the retry the screen shows 7.
    s.set_picture_after_look(1, 7);
    let out = run(&s).await;
    assert_done(&out, 1);
    assert_eq!(s.screen.done().len(), 1, "the click ran");
    // The check's two looks, then the recording's own.
    assert_eq!(s.screen.looks_between()[0], 3);
    assert_eq!(s.logged_tools(), ["click", "screenshot", "run_workflow"]);
}

#[tokio::test]
async fn the_screen_is_checked_again_before_each_step() {
    // Step 1 matches the screen before it; step 2's reference is still the
    // picture before step 1, which the click changed: it stops there.
    let s = Session::new();
    save(
        &s,
        &[click(), click()],
        vec![(1, picture_reference(0)), (2, picture_reference(0))],
    );
    let out = run(&s).await;
    assert_stopped(
        &s,
        &out,
        &stopped_at("w", 2, 2, "click", &differs(CENTRE_PIXELS)),
    );
    assert_eq!(s.screen.done().len(), 1);
}

#[tokio::test]
async fn one_forty_four_differing_pixels_match() {
    let s = Session::new();
    save(&s, &[click()], vec![(1, reference_with(0, MOST_DIFFERING))]);
    assert_done(&run(&s).await, 1);
    assert_eq!(s.screen.done().len(), 1);
}

#[tokio::test]
async fn one_forty_five_differ_and_the_reason_says_how_many() {
    let s = Session::new();
    save(
        &s,
        &[press("a"), click()],
        vec![(2, reference_with(1, MOST_DIFFERING + 1))],
    );
    let out = run(&s).await;
    let why = differs(MOST_DIFFERING + 1);
    assert_eq!(
        why,
        "the screen around the target doesn't look as it did when the workflow was saved \
         (145 of 3600 pixels differ; at most 144 may)"
    );
    assert_stopped(&s, &out, &stopped_at("w", 2, 2, "click", &why));
    assert_eq!(s.screen.done(), [key("a")]);
}

#[tokio::test]
async fn a_reference_that_matches_in_other_png_bytes_still_matches() {
    // The screen's PNG is RGB, the reference RGBA: pixels are compared, not
    // files.
    let s = Session::new();
    s.set_reencode(true);
    let rgba: Vec<u8> = picture_rgb(0)
        .as_chunks::<3>()
        .0
        .iter()
        .take(SIDE * SIDE)
        .flat_map(|p| [p[0], p[1], p[2], 255])
        .collect();
    save(&s, &[click()], vec![(1, rgba_png(&rgba))]);
    assert_done(&run(&s).await, 1);
}
