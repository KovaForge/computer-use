//! #193: the daemon records each session's steps in memory (tool, full
//! arguments, a 64×64 reference image around a click's, scroll's or drag's
//! target), writes nothing to disk, and drops them when the session ends.
//! Written from the spec alone; spec193/ says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../spec193/mod.rs"]
mod spec193;

use serde_json::{Value, json};
use spec193::fake::{Admission, FAILING_X, HEIGHT, Session, WIDTH, screen_rgba};
use spec193::{MAX_RECORDED, SIDE, reference_window};
use tools::{RecordedStep, Reference};

/// Each recorded step as (number, tool, arguments).
fn steps(session: &Session) -> Vec<(u64, String, Value)> {
    session
        .recording
        .steps()
        .into_iter()
        .map(|s| (s.number, s.tool, Value::Object(s.arguments)))
        .collect()
}

/// (number, tool, arguments) as `steps` gives them.
fn step(number: u64, tool: &str, arguments: Value) -> (u64, String, Value) {
    (number, tool.to_owned(), arguments)
}

/// What the reference of a step targeting (`x`, `y`) must be, the screen
/// having done `frame` actions when it was taken.
fn expected(x: u32, y: u32, frame: u32) -> Reference {
    let ((left, top), rgba) = reference_window(WIDTH, HEIGHT, &screen_rgba(frame), x, y);
    Reference { left, top, rgba }
}

/// The only step recorded, which must have a reference.
fn only_reference(session: &Session) -> Reference {
    let steps = session.recording.steps();
    assert_eq!(steps.len(), 1, "one step: {:?}", tools_of(&steps));
    steps[0].reference.clone().expect("a reference image")
}

fn tools_of(steps: &[RecordedStep]) -> Vec<&str> {
    steps.iter().map(|s| s.tool.as_str()).collect()
}

/// A screen whose every pixel says where it is: (x, y, x + y, 255), low bytes.
fn numbered(width: u32, height: u32) -> Vec<u8> {
    (0..height)
        .flat_map(|y| (0..width).flat_map(move |x| [x as u8, y as u8, (x + y) as u8, 255]))
        .collect()
}

/// The pixel at (`col`, `row`) of a reference window.
fn pixel(window: &[u8], col: u32, row: u32) -> [u8; 4] {
    let i = ((row * SIDE + col) * 4) as usize;
    [window[i], window[i + 1], window[i + 2], window[i + 3]]
}

#[test]
fn the_reference_window_is_centred_and_moved_inside_at_the_edges() {
    let (width, height) = (1280, 800);
    let screen = numbered(width, height);
    for ((x, y), corner) in [
        ((640, 400), (608, 368)),
        ((0, 0), (0, 0)),
        ((10, 20), (0, 0)),
        ((1279, 799), (1216, 736)),
        ((1250, 5), (1216, 0)),
    ] {
        let (at, window) = reference_window(width, height, &screen, x, y);
        assert_eq!(at, corner, "target ({x}, {y})");
        assert_eq!(window.len(), (SIDE * SIDE * 4) as usize);
        let (left, top) = at;
        assert_eq!(
            pixel(&window, x - left, y - top),
            [x as u8, y as u8, (x + y) as u8, 255]
        );
    }
}

#[test]
fn a_screen_smaller_than_the_window_leaves_the_rest_empty() {
    let screen = numbered(40, 30);
    let (at, window) = reference_window(40, 30, &screen, 20, 10);
    assert_eq!(at, (0, 0));
    assert_eq!(pixel(&window, 39, 29), [39, 29, 68, 255]);
    assert_eq!(pixel(&window, 40, 0), [0; 4]);
    assert_eq!(pixel(&window, 0, 30), [0; 4]);
}

#[tokio::test]
async fn the_recorded_steps_are_the_calls_in_order() {
    let s = Session::new();
    let calls = [
        ("launch_app", json!({"app": "foot", "args": ["-e", "sh"]})),
        ("click", json!({"x": 640, "y": 400})),
        ("type", json!({"text": "Ada"})),
        ("key", json!({"keys": "Tab"})),
        ("move", json!({"x": 10, "y": 20})),
        (
            "scroll",
            json!({"x": 300, "y": 300, "direction": "up", "amount": 2}),
        ),
        ("drag", json!({"x1": 100, "y1": 100, "x2": 200, "y2": 220})),
        ("open_url", json!({"url": "https://example.com/a"})),
    ];
    for (tool, args) in &calls {
        s.ok(tool, args.clone()).await;
    }
    let want: Vec<_> = (1..)
        .zip(&calls)
        .map(|(n, (tool, args))| step(n, tool, args.clone()))
        .collect();
    assert_eq!(steps(&s), want);
    for st in s.recording.steps() {
        assert_eq!(
            st.reference.is_some(),
            spec193::TARGETED.contains(&st.tool.as_str()),
            "only click, scroll and drag have a reference image ({})",
            st.tool
        );
    }
}

#[tokio::test]
async fn a_new_recording_is_empty() {
    assert!(tools::Recording::new().steps().is_empty());
    assert!(tools::Recording::default().steps().is_empty());
    assert!(Session::new().recording.steps().is_empty());
}

#[tokio::test]
async fn screenshot_calls_are_not_recorded() {
    let s = Session::new();
    s.ok("screenshot", json!({})).await;
    s.ok("click", json!({"x": 50, "y": 60, "screenshot": true}))
        .await;
    s.ok("screenshot", json!({})).await;
    assert_eq!(
        steps(&s),
        [step(
            1,
            "click",
            json!({"x": 50, "y": 60, "screenshot": true})
        )],
        "neither a screenshot call nor the one `screenshot: true` adds is a step"
    );
}

#[tokio::test]
async fn a_batch_records_each_of_its_steps_not_itself() {
    let s = Session::new();
    s.ok("key", json!({"keys": "Escape"})).await;
    s.ok(
        "batch",
        json!({"steps": [
            {"action": "click", "x": 200, "y": 150},
            {"action": "type", "text": "hello"},
            {"action": "key", "keys": "Return"},
        ]}),
    )
    .await;
    s.ok("move", json!({"x": 1, "y": 2})).await;
    assert_eq!(
        steps(&s),
        [
            step(1, "key", json!({"keys": "Escape"})),
            step(2, "click", json!({"x": 200, "y": 150})),
            step(3, "type", json!({"text": "hello"})),
            step(4, "key", json!({"keys": "Return"})),
            step(5, "move", json!({"x": 1, "y": 2})),
        ],
        "a batch's steps are steps of their own, without `action`, and its screenshot isn't one"
    );
}

#[tokio::test]
async fn a_batch_that_fails_part_way_records_the_steps_before_the_failure() {
    let s = Session::new();
    let out = s
        .call(
            "batch",
            json!({"screenshot": false, "steps": [
                {"action": "type", "text": "one"},
                {"action": "click", "x": 30, "y": 40},
                {"action": "click", "x": FAILING_X, "y": 40},
                {"action": "type", "text": "never"},
            ]}),
        )
        .await
        .unwrap();
    assert!(out.is_error, "step 3 fails: {out:?}");
    assert_eq!(
        steps(&s),
        [
            step(1, "type", json!({"text": "one"})),
            step(2, "click", json!({"x": 30, "y": 40})),
        ]
    );
}

#[tokio::test]
async fn a_batch_step_has_its_reference_from_just_before_it() {
    let s = Session::new();
    s.ok(
        "batch",
        json!({"screenshot": false, "steps": [
            {"action": "click", "x": 640, "y": 400},
            {"action": "type", "text": "x"},
            {"action": "scroll", "x": 700, "y": 300},
        ]}),
    )
    .await;
    let got = s.recording.steps();
    assert_eq!(tools_of(&got), ["click", "type", "scroll"]);
    assert_eq!(got[0].reference, Some(expected(640, 400, 0)));
    assert_eq!(got[1].reference, None);
    assert_eq!(
        got[2].reference,
        Some(expected(700, 300, 2)),
        "the scroll's reference shows the screen after the two steps before it"
    );
}

#[tokio::test]
async fn failed_calls_are_not_recorded() {
    let s = Session::new();
    let out = s.call("click", json!({"x": FAILING_X, "y": 5})).await;
    assert!(matches!(&out, Ok(o) if o.is_error), "{out:?}");
    s.set_admission(Admission::Refuse);
    let out = s.call("type", json!({"text": "refused"})).await;
    assert!(matches!(&out, Ok(o) if o.is_error), "{out:?}");
    let out = s
        .call("batch", json!({"steps": [{"action": "key", "keys": "a"}]}))
        .await;
    assert!(matches!(&out, Ok(o) if o.is_error), "{out:?}");
    assert!(steps(&s).is_empty(), "{:?}", steps(&s));
}

#[tokio::test]
async fn stopped_calls_are_not_recorded() {
    let s = Session::new();
    s.set_admission(Admission::Stop);
    let _ = s.call("click", json!({"x": 10, "y": 10})).await;
    let _ = s
        .call("batch", json!({"steps": [{"action": "key", "keys": "a"}]}))
        .await;
    s.set_admission(Admission::Let);
    s.set_stop_at_end(true);
    let out = s.call("type", json!({"text": "cut"})).await;
    assert!(matches!(&out, Ok(o) if o.is_error), "{out:?}");
    assert!(steps(&s).is_empty(), "{:?}", steps(&s));
}

#[tokio::test]
async fn invalid_calls_are_not_recorded() {
    let s = Session::new();
    assert!(s.call("nope", json!({"text": "x"})).await.is_err());
    assert!(s.call("click", json!({"x": "left", "y": 1})).await.is_err());
    assert!(
        s.call("click", json!({"x": 1, "y": 1, "screenshot": "yes"}))
            .await
            .is_err()
    );
    let bad_batch = s
        .call(
            "batch",
            json!({"steps": [
                {"action": "type", "text": "fine"},
                {"action": "click", "x": "bad", "y": 1},
            ]}),
        )
        .await;
    assert!(bad_batch.is_err(), "{bad_batch:?}");
    assert!(steps(&s).is_empty(), "{:?}", steps(&s));
    s.ok("key", json!({"keys": "a"})).await;
    assert_eq!(
        steps(&s),
        [step(1, "key", json!({"keys": "a"}))],
        "calls that weren't recorded take no number"
    );
}

#[tokio::test]
async fn the_arguments_are_kept_unredacted() {
    let s = Session::new();
    let url = "https://ada:pw@example.com/reset?token=hcSecret9#frag";
    let calls = [
        ("type", json!({"text": "hcSecretPassw0rd"})),
        ("key", json!({"keys": "z"})),
        ("open_url", json!({"url": url, "screenshot": false})),
        (
            "launch_app",
            json!({"app": "foot", "args": ["--title", "hcSecretTitle"]}),
        ),
    ];
    for (tool, args) in &calls {
        s.ok(tool, args.clone()).await;
    }
    s.ok(
        "batch",
        json!({"screenshot": false, "steps": [{"action": "type", "text": "hcSecretInBatch"}]}),
    )
    .await;
    let mut want: Vec<_> = (1..)
        .zip(&calls)
        .map(|(n, (tool, args))| step(n, tool, args.clone()))
        .collect();
    want.push(step(5, "type", json!({"text": "hcSecretInBatch"})));
    assert_eq!(
        steps(&s),
        want,
        "the arguments exactly as sent, not as the log keeps them"
    );
}

#[tokio::test]
async fn the_reference_screenshot_is_not_a_call_of_its_own() {
    let s = Session::new();
    s.ok("click", json!({"x": 640, "y": 400})).await;
    s.ok("drag", json!({"x1": 10, "y1": 10, "x2": 90, "y2": 90}))
        .await;
    s.ok(
        "batch",
        json!({"screenshot": false, "steps": [{"action": "scroll", "x": 5, "y": 5}]}),
    )
    .await;
    assert_eq!(
        s.logged(),
        ["click", "drag", "scroll", "batch"],
        "the action log gets no record for the reference images"
    );
}

#[tokio::test]
async fn the_reference_is_64_by_64_and_centred_on_a_click() {
    let s = Session::new();
    s.ok("click", json!({"x": 640, "y": 400})).await;
    let got = only_reference(&s);
    assert_eq!(got.rgba.len(), (SIDE * SIDE * 4) as usize);
    assert_eq!((got.left, got.top), (608, 368));
    assert_eq!(
        got,
        expected(640, 400, 0),
        "the screen before the click, around it"
    );
}

#[tokio::test]
async fn the_reference_is_taken_before_the_step_acts() {
    let s = Session::new();
    s.ok("key", json!({"keys": "a"})).await;
    s.ok("key", json!({"keys": "b"})).await;
    s.ok("click", json!({"x": 320, "y": 240})).await;
    assert_eq!(s.screen.frame(), 3);
    let got = s.recording.steps()[2]
        .reference
        .clone()
        .expect("a reference");
    assert_eq!(
        got,
        expected(320, 240, 2),
        "the screen as it was just before the click"
    );
}

#[tokio::test]
async fn the_reference_window_moves_inward_at_the_edges() {
    for (x, y, corner) in [
        (0, 0, (0, 0)),
        (5, 790, (0, 736)),
        (1279, 0, (1216, 0)),
        (1279, 799, (1216, 736)),
        (31, 400, (0, 368)),
        (1248, 400, (1216, 368)),
    ] {
        let s = Session::new();
        s.ok("click", json!({"x": x, "y": y})).await;
        let got = only_reference(&s);
        assert_eq!((got.left, got.top), corner, "click at ({x}, {y})");
        assert_eq!(got, expected(x, y, 0), "click at ({x}, {y})");
    }
}

#[tokio::test]
async fn a_scroll_has_its_reference_around_its_point() {
    let s = Session::new();
    s.ok("scroll", json!({"x": 1270, "y": 3, "direction": "down"}))
        .await;
    assert_eq!(only_reference(&s), expected(1270, 3, 0));
}

#[tokio::test]
async fn a_drag_has_its_reference_around_where_it_presses() {
    let s = Session::new();
    s.ok("drag", json!({"x1": 900, "y1": 500, "x2": 100, "y2": 100}))
        .await;
    assert_eq!(only_reference(&s), expected(900, 500, 0));
    let s = Session::new();
    s.ok("drag", json!({"x1": 1275, "y1": 795, "x2": 600, "y2": 300}))
        .await;
    let got = only_reference(&s);
    assert_eq!((got.left, got.top), (1216, 736));
    assert_eq!(got, expected(1275, 795, 0));
    let s = Session::new();
    s.ok(
        "drag",
        json!({"points": [[400, 250], [520, 280], [640, 220]]}),
    )
    .await;
    assert_eq!(only_reference(&s), expected(400, 250, 0));
}

#[tokio::test]
async fn the_recording_keeps_the_newest_1000_steps() {
    let s = Session::new();
    let total = MAX_RECORDED + 5;
    for n in 1..=total {
        s.ok("type", json!({"text": format!("t{n}")})).await;
    }
    let got = steps(&s);
    assert_eq!(got.len(), MAX_RECORDED);
    assert_eq!(
        got[0],
        step(6, "type", json!({"text": "t6"})),
        "the oldest went first"
    );
    assert_eq!(
        got[MAX_RECORDED - 1],
        step(total as u64, "type", json!({"text": format!("t{total}")}))
    );
    let numbers: Vec<u64> = got.iter().map(|(n, _, _)| *n).collect();
    let want: Vec<u64> = (6..=total as u64).collect();
    assert_eq!(
        numbers, want,
        "numbers keep counting, in order, none reused"
    );
}

#[tokio::test]
async fn the_recording_holds_exactly_1000_at_the_cap() {
    let s = Session::new();
    for _ in 0..MAX_RECORDED {
        s.ok("key", json!({"keys": "a"})).await;
    }
    let got = steps(&s);
    assert_eq!(got.len(), MAX_RECORDED);
    assert_eq!(
        got[0].0, 1,
        "nothing is dropped until there are more than 1000"
    );
    s.ok("key", json!({"keys": "b"})).await;
    let got = steps(&s);
    assert_eq!(got.len(), MAX_RECORDED);
    assert_eq!(got[0].0, 2);
    assert_eq!(
        got[MAX_RECORDED - 1],
        step(1001, "key", json!({"keys": "b"}))
    );
}
