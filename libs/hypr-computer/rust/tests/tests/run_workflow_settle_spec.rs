//! #195: after each step the replay waits for the screen to settle: it looks
//! every `interval` from the moment the step returns, moves on at the first
//! look that shows the same pixels as the one before, and never waits past
//! `limit`. The looks are its own: not calls, not logged, not in the answer.
//! Written from the spec alone; spec195/ says what interface it assumes (its
//! fake session and screen are spec195/fake.rs).
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec195/mod.rs"]
mod spec195;

use std::time::{Duration, Instant};

use serde_json::json;
use spec195::fake::{After, Event, SHORT, Session};
use spec195::{SETTLE_INTERVAL, SETTLE_LIMIT, document, done, files, settle_looks};
use tools::{Content, Settle};

/// How much later than its limit a wait may end, for the scheduler.
const SLACK: Duration = Duration::from_millis(150);

/// A workflow `w` of `n` key presses, saved in `s`.
fn save_keys(s: &Session, n: usize) {
    let steps: Vec<_> = (0..n)
        .map(|i| ("key", json!({ "keys": format!("F{}", i + 1) }), None))
        .collect();
    s.put("w", files(&document("w", &[], &steps), vec![]));
}

/// Runs `w`, which must work: `done(n)` and a screenshot, nothing else.
async fn run(s: &Session, n: usize) {
    let out = s
        .call("run_workflow", json!({"name": "w"}))
        .await
        .expect("a result");
    assert!(!out.is_error, "{out:?}");
    assert_eq!(out.content.len(), 2, "{out:?}");
    assert_eq!(out.content[0], Content::Text(done(n)));
    assert!(matches!(out.content[1], Content::Image(_)), "{out:?}");
    // The looks are no calls: the log has the steps, one screenshot, and
    // the run.
    let mut want: Vec<String> = vec!["key".to_owned(); n];
    want.extend(["screenshot".to_owned(), "run_workflow".to_owned()]);
    assert_eq!(s.logged_tools(), want);
    assert!(s.recording.steps().iter().all(|st| st.tool == "key"));
}

/// For each step, how long from it to the next step (or, after the last,
/// to the last look: the final screenshot).
fn waits(s: &Session) -> Vec<Duration> {
    let timeline = s.screen.timeline();
    let acts: Vec<(usize, Instant)> = timeline
        .iter()
        .enumerate()
        .filter(|(_, (e, _))| matches!(e, Event::Did(_)))
        .map(|(i, (_, t))| (i, *t))
        .collect();
    let end = timeline.last().expect("a look at the end").1;
    acts.iter()
        .enumerate()
        .map(|(k, (_, at))| {
            let next = acts.get(k + 1).map(|(_, t)| *t).unwrap_or(end);
            next - *at
        })
        .collect()
}

#[test]
fn the_daemons_settle_is_a_tenth_of_a_second_up_to_three() {
    assert_eq!(
        Settle::REPLAY,
        Settle {
            interval: SETTLE_INTERVAL,
            limit: SETTLE_LIMIT,
        }
    );
}

#[tokio::test]
async fn a_screen_that_changes_k_times_settles_after_k_plus_two_looks() {
    for k in [0, 1, 3] {
        let s = Session::new();
        s.set_after(After::Changes(k));
        save_keys(&s, 3);
        run(&s, 3).await;
        let looks = settle_looks(k as usize);
        // None before the first step; then each step's; the last step's and
        // the final screenshot.
        assert_eq!(
            s.screen.looks_between(),
            [0, looks, looks, looks + 1],
            "{k} changes"
        );
        let waits = waits(&s);
        for wait in &waits[..2] {
            assert!(
                *wait >= SHORT.interval * (k + 1),
                "{k} changes: {} looks are {} intervals apart: {wait:?}",
                looks,
                k + 1
            );
            assert!(*wait < SHORT.limit, "{k} changes: it settled: {wait:?}");
        }
    }
}

#[tokio::test]
async fn pixels_are_compared_not_png_bytes() {
    let s = Session::new();
    s.set_after(After::Changes(1));
    s.set_reencode(true);
    save_keys(&s, 2);
    run(&s, 2).await;
    let looks = settle_looks(1);
    assert_eq!(s.screen.looks_between(), [0, looks, looks + 1]);
}

#[tokio::test]
async fn a_look_that_fails_ends_the_wait_at_once() {
    for after in [After::FirstLookFails, After::FirstLookUndecodable] {
        let s = Session::new();
        s.set_after(after);
        save_keys(&s, 3);
        run(&s, 3).await;
        assert_eq!(s.screen.looks_between(), [0, 1, 1, 2], "{after:?}");
        for wait in &waits(&s)[..2] {
            assert!(*wait < SHORT.limit / 2, "{after:?}: {wait:?}");
        }
    }
}

#[tokio::test]
async fn a_screen_that_never_settles_waits_the_limit_each_step() {
    let s = Session::new();
    s.set_after(After::NeverSettles);
    save_keys(&s, 2);
    let started = Instant::now();
    run(&s, 2).await;
    let took = started.elapsed();
    let most = (SHORT.limit.as_millis() / SHORT.interval.as_millis()) as usize + 2;
    let looks = s.screen.looks_between();
    assert_eq!(looks[0], 0);
    for (step, wait) in waits(&s).into_iter().enumerate() {
        assert!(wait >= SHORT.limit, "step {}: {wait:?}", step + 1);
        assert!(
            wait <= SHORT.limit + SLACK,
            "step {}: no wait past the limit: {wait:?}",
            step + 1
        );
        // Looks every interval: more than a few, never more than fit.
        let n = looks[step + 1];
        assert!((3..=most + 1).contains(&n), "step {}: {n} looks", step + 1);
    }
    assert!(took < (SHORT.limit + SLACK) * 2 + SLACK, "{took:?}");
}

/// The limit is wall-clock time: screenshots slower than the interval
/// don't stretch it. A screen that never settles gives up within the limit
/// plus the one screenshot under way when it passes.
#[tokio::test]
async fn slow_screenshots_dont_stretch_the_limit() {
    let settle = Settle {
        interval: Duration::from_millis(100),
        limit: Duration::from_millis(400),
    };
    let look = Duration::from_millis(300);
    let s = Session::settling(settle);
    s.set_after(After::NeverSettles);
    s.set_look_takes(look);
    save_keys(&s, 2);
    let started = Instant::now();
    run(&s, 2).await;
    let took = started.elapsed();
    let waits = waits(&s);
    assert_eq!(waits.len(), 2, "{waits:?}");
    for (step, wait) in waits.iter().enumerate() {
        assert!(
            *wait >= settle.limit,
            "step {}: it never settled, so it waits the limit: {wait:?}",
            step + 1
        );
        assert!(
            *wait <= settle.limit + look + SLACK,
            "step {}: gives up within the limit plus one screenshot \
             ({:?}): {wait:?}",
            step + 1,
            settle.limit + look
        );
    }
    // Two waits and the final screenshot, each bounded.
    assert!(
        took < (settle.limit + look + SLACK) * 2 + look + SLACK,
        "{took:?}"
    );
}

#[tokio::test]
async fn the_daemons_limit_is_three_seconds() {
    let s = Session::settling(Settle::REPLAY);
    s.set_after(After::NeverSettles);
    save_keys(&s, 1);
    run(&s, 1).await;
    let wait = waits(&s)[0];
    assert!(wait >= SETTLE_LIMIT, "{wait:?}");
    assert!(
        wait <= SETTLE_LIMIT + Duration::from_millis(500),
        "{wait:?}"
    );
    let looks = s.screen.looks_between()[1];
    let most = (SETTLE_LIMIT.as_millis() / SETTLE_INTERVAL.as_millis()) as usize + 2;
    assert!((20..=most).contains(&looks), "{looks} looks");
}
