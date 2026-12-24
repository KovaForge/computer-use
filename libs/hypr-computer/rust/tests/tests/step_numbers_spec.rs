//! Step numbers: every call of a recorded action tool (launch_app, click,
//! move, type, key, scroll, drag, open_url) that worked ends its text answer
//! with ` (step N)`, N being that step's number in the session's recording,
//! the number `save_workflow`'s `from_step` takes. In a `batch` each step's
//! line carries its own number. Calls that aren't recorded (screenshot,
//! save_workflow, run_workflow's own answer, forget_workflow, calls that
//! failed or were refused) get none, and use none up. Driven through
//! `tools::Registry` with spec195's fake session (a recording and a real
//! store). Written from the spec alone.
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec195/mod.rs"]
mod spec195;

use domain::workflows::WorkflowName;
use ports::Workflows;
use serde_json::{Map, Value, json};
use spec195::fake::{FAILING_X, Limits, Session};
use spec195::{document, done, files};
use tools::{CallError, Content, Registry, ToolOutput};

fn texts(out: &ToolOutput) -> Vec<&str> {
    out.content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.as_str()),
            Content::Image(_) => None,
        })
        .collect()
}

/// The first text of an answer: the action's own.
#[track_caller]
fn first_text(out: &ToolOutput) -> String {
    texts(out)
        .first()
        .unwrap_or_else(|| panic!("no text in {out:?}"))
        .to_string()
}

/// The step number a text ends with, ` (step N)`; `None` if it has none.
fn step_number(text: &str) -> Option<u64> {
    let rest = text.strip_suffix(')')?;
    let at = rest.rfind(" (step ")?;
    rest[at + " (step ".len()..].parse().ok()
}

/// Whether any text of an answer says a step number.
fn says_a_number(out: &ToolOutput) -> bool {
    texts(out)
        .iter()
        .any(|t| t.lines().any(|l| step_number(l).is_some()) || t.contains("(step "))
}

/// Calls `tool`, which must work; its answer.
async fn ok(s: &Session, tool: &str, args: Value) -> ToolOutput {
    match s.call(tool, args.clone()).await {
        Ok(out) if !out.is_error => out,
        other => panic!("{tool} {args} must work: {other:?}"),
    }
}

/// Calls `tool`, which must fail as a call (not as bad arguments); its answer.
async fn failed(s: &Session, tool: &str, args: Value) -> ToolOutput {
    match s.call(tool, args.clone()).await {
        Ok(out) if out.is_error => out,
        other => panic!("{tool} {args} must fail: {other:?}"),
    }
}

/// The numbers of the session's recorded steps, oldest first.
fn recorded(s: &Session) -> Vec<(u64, String)> {
    s.recording
        .steps()
        .into_iter()
        .map(|st| (st.number, st.tool))
        .collect()
}

#[test]
fn the_step_number_helper_reads_the_suffix() {
    assert_eq!(step_number("Clicked at (470, 120). (step 7)"), Some(7));
    assert_eq!(
        step_number("Step 2 (type): Typed 13 characters. (step 8)"),
        Some(8)
    );
    assert_eq!(step_number("Clicked at (470, 120)."), None);
    assert_eq!(step_number("Step 2 (type): Typed 13 characters."), None);
}

#[tokio::test]
async fn each_recorded_action_ends_its_answer_with_its_step_number() {
    let s = Session::new();
    let calls: [(&str, Value); 8] = [
        ("launch_app", json!({"app": "foot"})),
        ("click", json!({"x": 10, "y": 20})),
        ("move", json!({"x": 5, "y": 6})),
        ("type", json!({"text": "hello"})),
        ("key", json!({"keys": "Tab"})),
        ("scroll", json!({"x": 30, "y": 40, "amount": 2})),
        ("drag", json!({"x1": 1, "y1": 2, "x2": 50, "y2": 60})),
        (
            "open_url",
            json!({"url": "https://example.com/", "screenshot": false}),
        ),
    ];
    for (n, (tool, args)) in (1..).zip(calls) {
        let out = ok(&s, tool, args).await;
        let text = first_text(&out);
        assert!(
            text.ends_with(&format!(" (step {n})")),
            "{tool}'s answer must end with \" (step {n})\": {text:?}"
        );
        assert_eq!(step_number(&text), Some(n), "{tool}: {text:?}");
    }
    let numbers: Vec<u64> = recorded(&s).into_iter().map(|(n, _)| n).collect();
    assert_eq!(numbers, (1..=8).collect::<Vec<_>>(), "the same numbers");
}

#[tokio::test]
async fn the_number_follows_the_actions_own_text() {
    let s = Session::new();
    let expect = [
        (
            "click",
            json!({"x": 70, "y": 12}),
            "Clicked at (70, 12). (step 1)",
        ),
        (
            "type",
            json!({"text": "Hello, world!"}),
            "Typed 13 characters. (step 2)",
        ),
        ("key", json!({"keys": "Return"}), "Pressed Return. (step 3)"),
        (
            "move",
            json!({"x": 3, "y": 4}),
            "Moved the pointer to (3, 4). (step 4)",
        ),
        (
            "scroll",
            json!({"x": 30, "y": 40, "amount": 2}),
            "Scrolled down 2 notches at (30, 40). (step 5)",
        ),
        (
            "drag",
            json!({"x1": 1, "y1": 2, "x2": 50, "y2": 60}),
            "Dragged from (1, 2) to (50, 60). (step 6)",
        ),
    ];
    for (tool, args, text) in expect {
        let out = ok(&s, tool, args).await;
        assert_eq!(first_text(&out), text, "{tool}");
    }
}

#[tokio::test]
async fn an_action_with_a_screenshot_still_says_its_number() {
    let s = Session::new();
    let out = ok(&s, "click", json!({"x": 10, "y": 20, "screenshot": true})).await;
    assert_eq!(first_text(&out), "Clicked at (10, 20). (step 1)");
    assert!(
        out.content.iter().any(|c| matches!(c, Content::Image(_))),
        "the screenshot is there too: {out:?}"
    );
    let out = ok(&s, "open_url", json!({"url": "https://example.com/"})).await;
    assert_eq!(step_number(&first_text(&out)), Some(2), "{out:?}");
}

#[tokio::test]
async fn a_batch_numbers_each_of_its_steps() {
    let s = Session::new();
    ok(&s, "click", json!({"x": 1, "y": 1})).await;
    let out = ok(
        &s,
        "batch",
        json!({
            "steps": [
                {"action": "click", "x": 70, "y": 12},
                {"action": "type", "text": "Hello, world!"},
                {"action": "key", "keys": "Return"},
            ],
            "screenshot": false,
        }),
    )
    .await;
    assert_eq!(
        texts(&out),
        ["Step 1 (click): Clicked at (70, 12). (step 2)\n\
          Step 2 (type): Typed 13 characters. (step 3)\n\
          Step 3 (key): Pressed Return. (step 4)"],
        "each line its own number, and none for the batch itself"
    );
    let after = ok(&s, "key", json!({"keys": "Tab"})).await;
    assert_eq!(first_text(&after), "Pressed Tab. (step 5)");
}

#[tokio::test]
async fn a_batch_with_its_screenshot_numbers_its_steps_and_not_the_screenshot() {
    let s = Session::new();
    let out = ok(
        &s,
        "batch",
        json!({"steps": [
            {"action": "move", "x": 3, "y": 4},
            {"action": "type", "text": "ab"},
        ]}),
    )
    .await;
    let text = texts(&out).join("\n");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[..2],
        [
            "Step 1 (move): Moved the pointer to (3, 4). (step 1)",
            "Step 2 (type): Typed 2 characters. (step 2)",
        ],
        "{text}"
    );
    assert!(
        lines[2..].iter().all(|l| !l.contains("(step ")),
        "the screenshot is no step: {text}"
    );
    assert_eq!(recorded(&s).len(), 2);
}

#[tokio::test]
async fn a_failed_batch_step_has_no_number_and_uses_none_up() {
    let s = Session::new();
    let out = failed(
        &s,
        "batch",
        json!({
            "steps": [
                {"action": "type", "text": "abc"},
                {"action": "click", "x": FAILING_X, "y": 10},
                {"action": "key", "keys": "Return"},
            ],
            "screenshot": false,
        }),
    )
    .await;
    let text = texts(&out).join("\n");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Step 1 (type): Typed 3 characters. (step 1)");
    assert!(lines[1].starts_with("Step 2 (click): "), "{text}");
    assert_eq!(step_number(lines[1]), None, "a failed step: {text}");
    assert!(!lines[1].contains("(step "), "{text}");
    assert!(lines[2..].iter().all(|l| !l.contains("(step ")), "{text}");
    let next = ok(&s, "click", json!({"x": 5, "y": 5})).await;
    assert_eq!(first_text(&next), "Clicked at (5, 5). (step 2)");
}

#[tokio::test]
async fn calls_that_are_not_steps_get_no_number_and_use_none_up() {
    let s = Session::new();
    let first = ok(&s, "click", json!({"x": 10, "y": 10})).await;
    assert_eq!(step_number(&first_text(&first)), Some(1));

    let shot = ok(&s, "screenshot", json!({})).await;
    assert!(!says_a_number(&shot), "screenshot: {shot:?}");

    let broke = failed(&s, "click", json!({"x": FAILING_X, "y": 10})).await;
    assert!(!says_a_number(&broke), "a failed click: {broke:?}");

    match s.call("click", json!({"x": "left"})).await {
        Err(CallError::InvalidArguments(why)) => {
            assert!(!why.contains("(step "), "{why}")
        }
        other => panic!("bad arguments must be refused: {other:?}"),
    }

    s.set_limits(Limits::ReadOnly);
    let refused = failed(&s, "type", json!({"text": "no"})).await;
    assert!(!says_a_number(&refused), "a refused call: {refused:?}");
    s.set_limits(Limits::None);

    let next = ok(&s, "type", json!({"text": "yes"})).await;
    assert_eq!(
        first_text(&next),
        "Typed 3 characters. (step 2)",
        "nothing in between used a number up"
    );
    assert_eq!(
        recorded(&s),
        [(1, "click".to_owned()), (2, "type".to_owned())]
    );
}

#[tokio::test]
async fn workflow_tools_get_no_number_and_a_run_s_steps_use_numbers_up() {
    let s = Session::new();
    ok(&s, "click", json!({"x": 10, "y": 10})).await;
    ok(&s, "key", json!({"keys": "Tab"})).await;

    let saved = ok(
        &s,
        "save_workflow",
        json!({"name": "w", "description": "Presses Tab.", "from_step": 2}),
    )
    .await;
    assert!(!says_a_number(&saved), "save_workflow: {saved:?}");

    let ran = ok(&s, "run_workflow", json!({"name": "w"})).await;
    assert_eq!(
        texts(&ran),
        [done(1)],
        "run_workflow's own answer has no number"
    );

    // The run's step was recorded as step 3, so the next action is step 4.
    let next = ok(&s, "key", json!({"keys": "Return"})).await;
    assert_eq!(first_text(&next), "Pressed Return. (step 4)");
    assert_eq!(
        recorded(&s).iter().map(|(n, _)| *n).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );

    // A workflow saved straight into the store, then forgotten.
    let doc = document("x", &[], &[("key", json!({"keys": "Tab"}), None)]);
    s.put("x", files(&doc, vec![]));
    let forgot = ok(&s, "forget_workflow", json!({"name": "x"})).await;
    assert!(!says_a_number(&forgot), "forget_workflow: {forgot:?}");
    let last = ok(&s, "move", json!({"x": 1, "y": 1})).await;
    assert_eq!(step_number(&first_text(&last)), Some(5));
}

#[tokio::test]
async fn from_step_with_the_number_an_answer_gave_saves_from_that_step() {
    let s = Session::new();
    // Some numbers and some calls that aren't steps, so B isn't step 2.
    ok(&s, "type", json!({"text": "warm-up"})).await;
    ok(&s, "screenshot", json!({})).await;
    failed(&s, "click", json!({"x": FAILING_X, "y": 1})).await;

    let a = ok(&s, "click", json!({"x": 10, "y": 10})).await;
    let b = ok(&s, "type", json!({"text": "hcStepB"})).await;
    let c = ok(&s, "key", json!({"keys": "Return"})).await;
    let number = |out: &ToolOutput| {
        let text = first_text(out);
        step_number(&text).unwrap_or_else(|| panic!("no step number in {text:?}"))
    };
    let (na, nb, nc) = (number(&a), number(&b), number(&c));
    assert_eq!((na + 1, nb + 1), (nb, nc), "consecutive: {na}, {nb}, {nc}");

    let saved = ok(
        &s,
        "save_workflow",
        json!({"name": "bc", "description": "B and C.", "from_step": nb, "fixed": ["hcStepB"]}),
    )
    .await;
    let text = texts(&saved).join("\n");
    assert!(
        text.contains(&format!("2 steps (session steps {nb} to {nc})")),
        "{text}"
    );

    let name = WorkflowName::parse("bc").unwrap();
    let bytes = s
        .store()
        .read(&name, spec194::WORKFLOW_FILE)
        .unwrap()
        .expect("workflow bc is saved");
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    let steps: Vec<(&str, &Value)> = saved["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|st| (st["tool"].as_str().unwrap(), &st["arguments"]))
        .collect();
    assert_eq!(
        steps,
        [
            ("type", &json!({"text": "hcStepB"})),
            ("key", &json!({"keys": "Return"})),
        ],
        "exactly B and C"
    );
}

#[test]
fn save_workflow_says_where_the_step_numbers_are() {
    let s = Session::new();
    let spec = Registry::builtin()
        .list_for(&s)
        .into_iter()
        .find(|t| t.name == "save_workflow")
        .expect("save_workflow is listed");
    let schema: &Map<String, Value> = &spec.input_schema;
    let from_step = schema["properties"]["from_step"]["description"]
        .as_str()
        .expect("from_step has a description")
        .to_lowercase();
    assert!(
        from_step.contains("answer"),
        "from_step must say the number is in each action's answer: {from_step:?}"
    );
}

#[tokio::test]
async fn past_the_recording_cap_numbers_keep_climbing_and_from_step_still_matches() {
    let s = Session::new();
    // 21 batches of 50 moves: 1050 steps, more than the 1000 the recording holds.
    let mut last = 0;
    for b in 0..21u64 {
        let steps: Vec<Value> = (0..50)
            .map(|i| json!({"action": "move", "x": i, "y": b}))
            .collect();
        let out = ok(&s, "batch", json!({"steps": steps, "screenshot": false})).await;
        let text = texts(&out).join("\n");
        for line in text.lines() {
            let n = step_number(line).unwrap_or_else(|| panic!("no number: {line:?}"));
            assert_eq!(n, last + 1, "numbers climb by one, never reused: {line:?}");
            last = n;
        }
    }
    assert_eq!(last, 1050);
    let held = recorded(&s);
    assert_eq!(held.len(), 1000, "the oldest are dropped");
    assert_eq!(held.first().map(|(n, _)| *n), Some(51));
    assert_eq!(held.last().map(|(n, _)| *n), Some(1050));

    let a = ok(&s, "type", json!({"text": "capA"})).await;
    let b = ok(&s, "key", json!({"keys": "Return"})).await;
    assert_eq!(first_text(&a), "Typed 4 characters. (step 1051)");
    assert_eq!(first_text(&b), "Pressed Return. (step 1052)");

    let saved = ok(
        &s,
        "save_workflow",
        json!({"name": "late", "description": "Past the cap.", "from_step": 1051}),
    )
    .await;
    let text = texts(&saved).join("\n");
    assert!(
        text.contains("2 steps (session steps 1051 to 1052)"),
        "{text}"
    );
    let name = WorkflowName::parse("late").unwrap();
    let bytes = s
        .store()
        .read(&name, spec194::WORKFLOW_FILE)
        .unwrap()
        .expect("workflow late is saved");
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    let steps: Vec<(&str, &Value)> = doc["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|st| (st["tool"].as_str().unwrap(), &st["arguments"]))
        .collect();
    assert_eq!(
        steps,
        [
            ("type", &json!({"text": {"input": "text_1"}})),
            ("key", &json!({"keys": "Return"})),
        ],
        "exactly the steps from 1051"
    );
}

#[tokio::test]
async fn a_batch_step_held_by_a_take_over_still_says_its_number() {
    let s = Session::new();
    ok(&s, "click", json!({"x": 1, "y": 1})).await;
    // Admission 1 was the click; hold the batch's second step (admission 3).
    s.hold_at(3);
    let call = ok(
        &s,
        "batch",
        json!({
            "steps": [
                {"action": "type", "text": "ab"},
                {"action": "key", "keys": "Return"},
            ],
            "screenshot": false,
        }),
    );
    let hand_back = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        s.release();
    };
    let (out, ()) = tokio::join!(call, hand_back);
    assert_eq!(
        texts(&out),
        ["Step 1 (type): Typed 2 characters. (step 2)\n\
          Step 2 (key): Pressed Return. (step 3)"],
        "each line keeps its number after the hold"
    );
}
