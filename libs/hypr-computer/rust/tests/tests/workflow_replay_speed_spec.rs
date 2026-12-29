//! Black-box specs for workflow replay speed and semantic `press_control`
//! recording resilience:
//! 1. `mismatch::look()` uses `Screen::reference_crop()` before falling back
//!    to full-screen `Screen::screenshot()`.
//! 2. `run_workflow` skips redundant post-step `settle::wait()` PNG polling on
//!    screens whose actions already settle (`Screen::settles_actions()`),
//!    while preserving settle polling for non-settling screens.
//! 3. Recording `press_control(id=...)` rewrites volatile IDs to unambiguous
//!    semantic `name`s (preserving `text`, `enter`, and secret tainting) so
//!    saved workflows replay reliably in fresh sessions without calling
//!    `controls` first.
//! 4. Real Chromium E2E verifying fast replay and fresh-session replay of
//!    `press_control(id=...)` workflows plus ambiguous-name preservation.
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec195/mod.rs"]
mod spec195;
#[path = "../spec26/mod.rs"]
mod spec26;

use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use adapters::workflows::WorkflowStore;
use domain::workflows::WorkflowName;
use ports::{
    Action, AppCommand, BoxFuture, ControlTarget, CropPatch, Launched, Png, PressedControl, Screen,
    ScreenError, Workflows,
};
use serde_json::{Map, Value, json};
use spec26::web::Page;
use spec194::{WORKFLOW_FILE, image_file};
use spec195::fake::{picture_colour, picture_png, picture_reference};
use spec195::{document, files};
use tools::{Admit, Call, CallError, Content, Recording, Registry, Settle, ToolOutput};

type LoggedCall = (String, Option<Map<String, Value>>);

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("JSON object")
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

fn solid_rgba(color: [u8; 3]) -> Vec<u8> {
    [color[0], color[1], color[2], 255].repeat(64 * 64)
}

// ============================================================================
// 1. mismatch::look() uses Screen::reference_crop() first, with fallback
// ============================================================================

struct CropTrackingScreen {
    /// Returns `None` from `reference_crop` when `false` (forces screenshot fallback).
    supports_crop: bool,
    /// Sequence of colors returned on successive `reference_crop` calls;
    /// once exhausted, repeats the last color.
    crop_colors: Mutex<Vec<[u8; 3]>>,
    screenshot_color: Mutex<[u8; 3]>,
    crop_calls: AtomicUsize,
    screenshot_calls: AtomicUsize,
    actions: Mutex<Vec<Action>>,
}

impl CropTrackingScreen {
    fn new(supports_crop: bool, crop_colors: Vec<[u8; 3]>, screenshot_color: [u8; 3]) -> Self {
        Self {
            supports_crop,
            crop_colors: Mutex::new(crop_colors),
            screenshot_color: Mutex::new(screenshot_color),
            crop_calls: AtomicUsize::new(0),
            screenshot_calls: AtomicUsize::new(0),
            actions: Mutex::new(Vec::new()),
        }
    }

    fn crops(&self) -> usize {
        self.crop_calls.load(Ordering::SeqCst)
    }

    fn screenshots(&self) -> usize {
        self.screenshot_calls.load(Ordering::SeqCst)
    }

    fn actions(&self) -> Vec<Action> {
        self.actions.lock().unwrap().clone()
    }
}

impl Screen for CropTrackingScreen {
    fn settles_actions(&self) -> bool {
        true
    }

    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        self.screenshot_calls.fetch_add(1, Ordering::SeqCst);
        let color = *self.screenshot_color.lock().unwrap();
        let n = if color == picture_colour(0) { 0 } else { 7 };
        Box::pin(async move { Ok(Png(picture_png(n, false))) })
    }

    fn reference_crop(
        &self,
        x: u32,
        y: u32,
        side: u32,
    ) -> BoxFuture<'_, Result<Option<CropPatch>, ScreenError>> {
        self.crop_calls.fetch_add(1, Ordering::SeqCst);
        if !self.supports_crop {
            return Box::pin(async { Ok(None) });
        }
        let left = x.saturating_sub(side / 2);
        let top = y.saturating_sub(side / 2);
        let color = {
            let mut colors = self.crop_colors.lock().unwrap();
            if colors.len() > 1 {
                colors.remove(0)
            } else {
                colors.first().copied().unwrap_or(picture_colour(0))
            }
        };
        let rgba = solid_rgba(color);
        Box::pin(async move { Ok(Some(CropPatch { left, top, rgba })) })
    }

    fn act(&self, action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        self.actions.lock().unwrap().push(action);
        Box::pin(async { Ok(()) })
    }

    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Ok(Launched::Window { pid: 1 }) })
    }
}

struct ReplayHarness<S: Screen + 'static> {
    screen: Arc<S>,
    recording: Recording,
    store: WorkflowStore,
    settle: Settle,
    logged: Mutex<Vec<LoggedCall>>,
    _dir: tempfile::TempDir,
}

impl<S: Screen + 'static> ReplayHarness<S> {
    fn new(screen: Arc<S>, settle: Settle) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = WorkflowStore::new(dir.path().join("workflows"));
        Self {
            screen,
            recording: Recording::new(),
            store,
            settle,
            logged: Mutex::new(Vec::new()),
            _dir: dir,
        }
    }

    fn with_store(screen: Arc<S>, store: WorkflowStore, dir: tempfile::TempDir) -> Self {
        Self {
            screen,
            recording: Recording::new(),
            store,
            settle: Settle {
                interval: Duration::from_millis(5),
                limit: Duration::from_millis(100),
            },
            logged: Mutex::new(Vec::new()),
            _dir: dir,
        }
    }

    fn put(&self, name: &str, files: Vec<(String, Vec<u8>)>) {
        self.store
            .save(&WorkflowName::parse(name).unwrap(), files)
            .unwrap();
    }

    async fn call(&self, tool: &str, args: Value) -> Result<ToolOutput, CallError> {
        Registry::builtin().call(self, tool, object(args)).await
    }

    fn logged(&self) -> Vec<LoggedCall> {
        self.logged.lock().unwrap().clone()
    }
}

impl<S: Screen + 'static> Admit for ReplayHarness<S> {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        let screen = self.screen.clone() as Arc<dyn Screen>;
        Box::pin(async move { Ok(screen) })
    }

    fn recording(&self) -> Option<&Recording> {
        Some(&self.recording)
    }

    fn workflows(&self) -> Option<&dyn Workflows> {
        Some(&self.store)
    }

    fn settle(&self) -> Settle {
        self.settle
    }

    fn log(&self, call: &Call<'_>) {
        self.logged
            .lock()
            .unwrap()
            .push((call.tool.to_owned(), call.arguments.clone()));
    }
}

#[tokio::test]
async fn mismatch_check_uses_reference_crop_and_falls_back_on_none() {
    let short_settle = Settle {
        interval: Duration::from_millis(5),
        limit: Duration::from_millis(100),
    };
    let click_step = ("click", json!({"x": 40, "y": 32}), Some((8, 0)));

    // 1. Matching reference_crop: 0 screenshots for mismatch or recording; only
    //    the 1 closing screenshot at the end of run_workflow.
    let screen = Arc::new(CropTrackingScreen::new(
        true,
        vec![picture_colour(0)],
        picture_colour(0),
    ));
    let h = ReplayHarness::new(screen.clone(), short_settle);
    h.put(
        "click-match",
        files(
            &document("click-match", &[], std::slice::from_ref(&click_step)),
            vec![(image_file(1), picture_reference(0))],
        ),
    );
    let out = h
        .call("run_workflow", json!({"name": "click-match"}))
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    assert_eq!(screen.actions().len(), 1);
    // 1 crop for mismatch::check + 1 crop for recording::reference = 2.
    assert_eq!(
        screen.crops(),
        2,
        "expected reference_crop for check + recording"
    );
    assert_eq!(
        screen.screenshots(),
        1,
        "only the final workflow screenshot should call full screenshot()"
    );

    // 2. Retry succeeds via reference_crop (first mismatches, second matches).
    let retry_screen = Arc::new(CropTrackingScreen::new(
        true,
        vec![picture_colour(7), picture_colour(0), picture_colour(0)],
        picture_colour(0),
    ));
    let h_retry = ReplayHarness::new(retry_screen.clone(), short_settle);
    h_retry.put(
        "click-retry",
        files(
            &document("click-retry", &[], std::slice::from_ref(&click_step)),
            vec![(image_file(1), picture_reference(0))],
        ),
    );
    let out = h_retry
        .call("run_workflow", json!({"name": "click-retry"}))
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    assert_eq!(retry_screen.actions().len(), 1);
    assert_eq!(
        retry_screen.crops(),
        3,
        "2 mismatch looks + 1 recording crop"
    );
    assert_eq!(retry_screen.screenshots(), 1);

    // 3. Persistent mismatch stops via reference_crop without extra screenshots.
    let miss_screen = Arc::new(CropTrackingScreen::new(
        true,
        vec![picture_colour(7)],
        picture_colour(7),
    ));
    let h_miss = ReplayHarness::new(miss_screen.clone(), short_settle);
    h_miss.put(
        "click-miss",
        files(
            &document("click-miss", &[], std::slice::from_ref(&click_step)),
            vec![(image_file(1), picture_reference(0))],
        ),
    );
    let out = h_miss
        .call("run_workflow", json!({"name": "click-miss"}))
        .await
        .unwrap();
    assert!(out.is_error, "{out:?}");
    assert!(texts(&out)[0].contains("doesn't look as it did"), "{out:?}");
    assert!(
        miss_screen.actions().is_empty(),
        "step must not run on mismatch"
    );
    assert_eq!(miss_screen.crops(), 2, "initial check + 1 retry");
    assert_eq!(
        miss_screen.screenshots(),
        1,
        "only the error closing screenshot"
    );

    // 4. Fallback when reference_crop returns Ok(None): uses screenshot() and matches.
    let fallback_screen = Arc::new(CropTrackingScreen::new(false, vec![], picture_colour(0)));
    let h_fb = ReplayHarness::new(fallback_screen.clone(), short_settle);
    h_fb.put(
        "click-fallback",
        files(
            &document("click-fallback", &[], &[click_step]),
            vec![(image_file(1), picture_reference(0))],
        ),
    );
    let out = h_fb
        .call("run_workflow", json!({"name": "click-fallback"}))
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    assert_eq!(fallback_screen.actions().len(), 1);
    assert_eq!(fallback_screen.crops(), 2, "attempted reference_crop first");
    assert_eq!(
        fallback_screen.screenshots(),
        3,
        "fallback screenshot for mismatch, recording, and final shot"
    );
}

// ============================================================================
// 2. Settling screens skip redundant post-step settle::wait() PNG polling
// ============================================================================

struct CaretAnimatingScreen {
    settles: bool,
    frame: AtomicUsize,
    screenshots: AtomicUsize,
}

impl CaretAnimatingScreen {
    fn new(settles: bool) -> Self {
        Self {
            settles,
            frame: AtomicUsize::new(0),
            screenshots: AtomicUsize::new(0),
        }
    }

    fn screenshots(&self) -> usize {
        self.screenshots.load(Ordering::SeqCst)
    }
}

impl Screen for CaretAnimatingScreen {
    fn settles_actions(&self) -> bool {
        self.settles
    }

    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        self.screenshots.fetch_add(1, Ordering::SeqCst);
        // Every frame differs (simulating a blinking caret or subtle animation).
        let n = self.frame.fetch_add(1, Ordering::SeqCst) as u32;
        Box::pin(async move { Ok(Png(picture_png(n, false))) })
    }

    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }

    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Ok(Launched::Window { pid: 1 }) })
    }

    fn press_control(
        &self,
        target: ControlTarget,
        _text: Option<String>,
        _enter: bool,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        Box::pin(async move {
            Ok(PressedControl {
                summary: format!("Pressed {target:?}."),
                canonical_name: None,
            })
        })
    }
}

#[tokio::test]
async fn settling_screen_skips_redundant_settle_polling_while_non_settling_keeps_it() {
    let steps = vec![
        ("key", json!({"keys": "Tab"}), None),
        ("type", json!({"text": "Ada"}), None),
        ("press_control", json!({"name": "Submit"}), None),
    ];

    // Settling screen with daemon's full 3s replay settle limit: must finish
    // immediately with only 1 screenshot (the closing one), never hitting the
    // 3s/step PNG polling ceiling.
    let fast = Arc::new(CaretAnimatingScreen::new(true));
    let h_fast = ReplayHarness::new(fast.clone(), Settle::REPLAY);
    h_fast.put("fast", files(&document("fast", &[], &steps), vec![]));
    let started = Instant::now();
    let out = h_fast
        .call("run_workflow", json!({"name": "fast"}))
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert!(!out.is_error, "{out:?}");
    assert_eq!(
        fast.screenshots(),
        1,
        "settling screen must take only the closing screenshot"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "settling screen must not sleep in settle::wait (took {elapsed:?})"
    );

    // Non-settling screen: retains full post-step settle::wait() PNG polling.
    let slow_settle = Settle {
        interval: Duration::from_millis(10),
        limit: Duration::from_millis(80),
    };
    let slow = Arc::new(CaretAnimatingScreen::new(false));
    let h_slow = ReplayHarness::new(slow.clone(), slow_settle);
    h_slow.put("slow", files(&document("slow", &[], &steps), vec![]));
    let started = Instant::now();
    let out = h_slow
        .call("run_workflow", json!({"name": "slow"}))
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert!(!out.is_error, "{out:?}");
    assert!(
        slow.screenshots() > 4,
        "non-settling screen must still poll screenshots in settle::wait (got {})",
        slow.screenshots()
    );
    assert!(
        elapsed >= slow_settle.limit * 3,
        "non-settling screen must still wait its settle limit (took {elapsed:?})"
    );
}

// ============================================================================
// 3. Semantic press_control(id=...) -> name recording & fresh-session replay
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedPress {
    target: ControlTarget,
    text: Option<String>,
    enter: bool,
}

struct SemanticControlScreen {
    /// Rejects `ControlTarget::Id` to simulate a fresh session that has not
    /// called `controls` yet.
    reject_ids: AtomicBool,
    calls: Mutex<Vec<RecordedPress>>,
}

impl SemanticControlScreen {
    fn new(reject_ids: bool) -> Self {
        Self {
            reject_ids: AtomicBool::new(reject_ids),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<RecordedPress> {
        self.calls.lock().unwrap().clone()
    }
}

impl Screen for SemanticControlScreen {
    fn settles_actions(&self) -> bool {
        true
    }

    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async { Ok(Png(picture_png(0, false))) })
    }

    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }

    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Ok(Launched::Window { pid: 1 }) })
    }

    fn press_control(
        &self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        if self.reject_ids.load(Ordering::SeqCst)
            && let ControlTarget::Id(id) = target
        {
            return Box::pin(async move {
                Err(ScreenError(format!(
                    "no control #{id} for the current front window; call `controls` first"
                )))
            });
        }
        self.calls.lock().unwrap().push(RecordedPress {
            target: target.clone(),
            text,
            enter,
        });
        let canonical_name = match &target {
            ControlTarget::Id(3) => Some("Email".to_owned()),
            ControlTarget::Id(4) => Some("API Token".to_owned()),
            ControlTarget::Id(5) => Some("Submit".to_owned()),
            // Ambiguous or unnamed control: cannot safely canonicalize.
            ControlTarget::Id(6) => None,
            ControlTarget::Name(n) => Some(n.clone()),
            ControlTarget::Id(_) => None,
        };
        Box::pin(async move {
            Ok(PressedControl {
                summary: format!("Pressed {target:?}."),
                canonical_name,
            })
        })
    }
}

#[tokio::test]
async fn press_control_id_canonicalizes_to_name_and_replays_in_fresh_session() {
    let dir = tempfile::tempdir().unwrap();
    let wf_dir = dir.path().join("workflows");
    let store1 = WorkflowStore::new(wf_dir.clone());
    let screen1 = Arc::new(SemanticControlScreen::new(false));
    let s1 = ReplayHarness::with_store(screen1, store1, dir);

    let email = "ada@example.com";
    let secret = "hcSemanticSecret99!";

    // Record by volatile id (standalone + inside batch + ambiguous id=6).
    let r1 = s1
        .call(
            "press_control",
            json!({"id": 3, "text": email, "screenshot": false}),
        )
        .await
        .unwrap();
    assert!(!r1.is_error, "{r1:?}");

    let r2 = s1
        .call(
            "press_control",
            json!({"id": 4, "text": secret, "enter": true, "screenshot": false}),
        )
        .await
        .unwrap();
    assert!(!r2.is_error, "{r2:?}");

    let r3 = s1
        .call(
            "batch",
            json!({
                "steps": [
                    {"action": "press_control", "id": 5},
                    {"action": "press_control", "id": 6},
                ],
                "screenshot": false,
            }),
        )
        .await
        .unwrap();
    assert!(!r3.is_error, "{r3:?}");

    // Action log must still redact `text` on press_control(id=...).
    let log_json = serde_json::to_string(&s1.logged()).unwrap();
    assert!(
        !log_json.contains(email) && !log_json.contains(secret),
        "action log leaked press_control text: {log_json}"
    );

    // Verify in-memory recording canonicalized unambiguous IDs to semantic names
    // while keeping ambiguous id=6 intact.
    let recorded = s1.recording.steps();
    assert_eq!(recorded.len(), 4);
    assert_eq!(recorded[0].arguments.get("id"), None);
    assert_eq!(recorded[0].arguments.get("name"), Some(&json!("Email")));
    assert_eq!(recorded[0].arguments.get("text"), Some(&json!(email)));

    assert_eq!(recorded[1].arguments.get("id"), None);
    assert_eq!(recorded[1].arguments.get("name"), Some(&json!("API Token")));
    assert_eq!(recorded[1].arguments.get("text"), Some(&json!(secret)));
    assert_eq!(recorded[1].arguments.get("enter"), Some(&json!(true)));

    assert_eq!(recorded[2].arguments.get("id"), None);
    assert_eq!(recorded[2].arguments.get("name"), Some(&json!("Submit")));

    assert_eq!(recorded[3].arguments.get("id"), Some(&json!(6)));
    assert_eq!(recorded[3].arguments.get("name"), None);

    // Save steps 1..=3 (all canonicalized) as a reusable workflow.
    // First test saving all 4 to verify id=6 stays intact on disk too.
    let saved_all = s1
        .call(
            "save_workflow",
            json!({
                "name": "all-four",
                "description": "Includes ambiguous control id.",
                "secret": [secret],
                "inputs": [{"text": email, "name": "email"}],
            }),
        )
        .await
        .unwrap();
    assert!(!saved_all.is_error, "{saved_all:?}");
    let all_doc: Value = serde_json::from_slice(
        &s1.store
            .read(&WorkflowName::parse("all-four").unwrap(), WORKFLOW_FILE)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        all_doc["steps"],
        json!([
            {"tool": "press_control", "arguments": {"name": "Email", "text": {"input": "email"}}},
            {"tool": "press_control", "arguments": {"name": "API Token", "text": {"input": "secret_1"}, "enter": true}},
            {"tool": "press_control", "arguments": {"name": "Submit"}},
            {"tool": "press_control", "arguments": {"id": 6}},
        ])
    );

    // Save a clean 3-step workflow (without ambiguous id=6) by starting fresh
    // steps in s1, then replay it in a brand-new session that rejects all IDs.
    let s1_clean_start = s1.recording.steps().len() as u64 + 1;
    for args in [
        json!({"id": 3, "text": email, "screenshot": false}),
        json!({"id": 4, "text": secret, "enter": true, "screenshot": false}),
        json!({"id": 5, "screenshot": false}),
    ] {
        let out = s1.call("press_control", args).await.unwrap();
        assert!(!out.is_error, "{out:?}");
    }
    let saved = s1
        .call(
            "save_workflow",
            json!({
                "name": "semantic-form",
                "description": "Fills form via semantic press_control names.",
                "from_step": s1_clean_start,
                "secret": [secret],
                "inputs": [{"text": email, "name": "email"}],
            }),
        )
        .await
        .unwrap();
    assert!(!saved.is_error, "{saved:?}");

    // Fresh session sharing the same workflow store on disk, with a screen that
    // rejects every ControlTarget::Id (no `controls` call beforehand).
    let fresh_screen = Arc::new(SemanticControlScreen::new(true));
    let fresh_dir = tempfile::tempdir().unwrap();
    let fresh_store = WorkflowStore::new(wf_dir);
    let s2 = ReplayHarness::with_store(fresh_screen.clone(), fresh_store, fresh_dir);

    let replayed_secret = "hcFreshSessionSecret77!";
    let ran = s2
        .call(
            "run_workflow",
            json!({
                "name": "semantic-form",
                "inputs": {"email": "grace@example.com", "secret_1": replayed_secret},
            }),
        )
        .await
        .unwrap();
    assert!(!ran.is_error, "fresh-session replay failed: {ran:?}");
    assert_eq!(
        fresh_screen.calls(),
        [
            RecordedPress {
                target: ControlTarget::Name("Email".to_owned()),
                text: Some("grace@example.com".to_owned()),
                enter: false,
            },
            RecordedPress {
                target: ControlTarget::Name("API Token".to_owned()),
                text: Some(replayed_secret.to_owned()),
                enter: true,
            },
            RecordedPress {
                target: ControlTarget::Name("Submit".to_owned()),
                text: None,
                enter: false,
            },
        ]
    );

    // Secret tainting must still refuse fixing the replayed secret.
    let err = s2
        .call(
            "save_workflow",
            json!({
                "name": "must-fail-fix",
                "description": "Tries to fix tainted press_control secret.",
                "fixed": [replayed_secret],
            }),
        )
        .await
        .expect_err("replayed secret must stay tainted");
    assert!(matches!(err, CallError::InvalidArguments(_)));
    assert!(!err.to_string().contains(replayed_secret));
}

// ============================================================================
// 4. Real Chromium E2E: fast replay & fresh-session press_control(id) replay
// ============================================================================

fn control_id(listed: &str, name: &str) -> u32 {
    let needle = format!("{name:?}");
    listed
        .lines()
        .find_map(|line| {
            line.contains(&needle)
                .then(|| line.split_whitespace().next()?.parse::<u32>().ok())
                .flatten()
        })
        .unwrap_or_else(|| panic!("control {name:?} not found in:\n{listed}"))
}

#[test]
fn chromium_press_control_id_workflow_replays_fast_in_fresh_session() {
    let mut a = spec26::Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page(
        "/signup",
        Page::html(
            r#"<!doctype html>
<html><head><title>Signup</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>Signup Form</h1>
  <p id="result">Waiting</p>
  <label for="full">Full Name</label>
  <input id="full" aria-label="Full Name" type="text" value="" />
  <label for="mail">Email Address</label>
  <input id="mail" aria-label="Email Address" type="text" value="" />
  <button id="submit" onclick="document.getElementById('result').textContent = 'Submitted: ' + document.getElementById('full').value + ' / ' + document.getElementById('mail').value">Submit Form</button>
  <button id="dup1" onclick="document.getElementById('result').textContent = 'Dup1'">Duplicate Action</button>
  <button id="dup2" onclick="document.getElementById('result').textContent = 'Dup2'">Duplicate Action</button>
</body></html>"#,
        ),
    );

    let url = a.web.url("/signup");
    a.shim.open(&url);

    let listed = a.shim.ok("controls", json!({})).text();
    let full_id = control_id(&listed, "Full Name");
    let email_id = control_id(&listed, "Email Address");
    let submit_id = control_id(&listed, "Submit Form");

    // Record steps using volatile numeric `id`s only.
    a.shim.ok(
        "press_control",
        json!({"id": full_id, "text": "Ada Lovelace", "screenshot": false}),
    );
    a.shim.ok(
        "press_control",
        json!({"id": email_id, "text": "ada@example.com", "screenshot": false}),
    );
    a.shim.ok(
        "press_control",
        json!({"id": submit_id, "screenshot": false}),
    );

    let check = a.shim.ok("read_screen", json!({})).text();
    assert!(
        check.contains("Submitted: Ada Lovelace / ada@example.com"),
        "expected form submission during recording: {check}"
    );

    // Save the full workflow (steps 1..=4: open_url + 3 press_controls).
    a.shim.ok(
        "save_workflow",
        json!({
            "name": "signup-e2e",
            "description": "Open signup and submit via press_control",
            "fixed": [url],
            "inputs": [
                {"text": "Ada Lovelace", "name": "full_name"},
                {"text": "ada@example.com", "name": "email"},
            ],
        }),
    );

    // Also save a press_control-only workflow (steps 2..=4) to benchmark pure
    // replay speed without browser cold-start overhead.
    a.shim.ok(
        "save_workflow",
        json!({
            "name": "signup-fill",
            "description": "Fill and submit signup form on current page",
            "from_step": 2,
            "inputs": [
                {"text": "Ada Lovelace", "name": "full_name"},
                {"text": "ada@example.com", "name": "email"},
            ],
        }),
    );

    // Verify saved workflow.json canonicalized all 3 unambiguous IDs to names.
    let saved_path = a
        .env
        .home()
        .join(".local/share/hypr-computer/workflows/signup-e2e/workflow.json");
    let saved_doc: Value = serde_json::from_slice(&fs::read(&saved_path).unwrap()).unwrap();
    assert_eq!(
        saved_doc["steps"][1]["arguments"],
        json!({"name": "Full Name", "text": {"input": "full_name"}})
    );
    assert_eq!(
        saved_doc["steps"][2]["arguments"],
        json!({"name": "Email Address", "text": {"input": "email"}})
    );
    assert_eq!(
        saved_doc["steps"][3]["arguments"],
        json!({"name": "Submit Form"})
    );

    // Ambiguous duplicate-named control must preserve its numeric `id`.
    let dup_listed = a.shim.ok("controls", json!({})).text();
    let dup_id = control_id(&dup_listed, "Duplicate Action");
    a.shim
        .ok("press_control", json!({"id": dup_id, "screenshot": false}));
    a.shim.ok(
        "save_workflow",
        json!({
            "name": "dup-control",
            "description": "Press ambiguous control by id",
            "from_step": 5,
        }),
    );
    let dup_path = a
        .env
        .home()
        .join(".local/share/hypr-computer/workflows/dup-control/workflow.json");
    let dup_doc: Value = serde_json::from_slice(&fs::read(&dup_path).unwrap()).unwrap();
    assert_eq!(dup_doc["steps"][0]["arguments"], json!({"id": dup_id}));

    // Fresh agent session: NEVER calls `controls`, yet replays `signup-e2e`
    // cleanly via canonicalized semantic names!
    let mut fresh = a.another();
    let replayed = fresh.ok(
        "run_workflow",
        json!({
            "name": "signup-e2e",
            "inputs": {
                "full_name": "Grace Hopper",
                "email": "grace@example.com",
            },
        }),
    );
    assert!(
        replayed.text().contains("done: 4 steps"),
        "expected done: 4 steps, got: {}",
        replayed.text()
    );
    let after = fresh.ok("read_screen", json!({})).text();
    assert!(
        after.contains("Submitted: Grace Hopper / grace@example.com"),
        "fresh-session replay did not submit form: {after}"
    );

    // Measure pure 3-step press_control replay speed on warm browser page
    // (with focused inputs & blinking carets that previously hit 3s/step).
    let started = Instant::now();
    let fast_run = fresh.ok(
        "run_workflow",
        json!({
            "name": "signup-fill",
            "inputs": {
                "full_name": "Katherine Johnson",
                "email": "katherine@example.com",
            },
        }),
    );
    let took = started.elapsed();
    assert!(
        fast_run.text().contains("done: 3 steps"),
        "{}",
        fast_run.text()
    );
    assert!(
        took < Duration::from_secs(4),
        "3-step press_control replay took {took:?} (expected < 4s without 3s/step settle polling)"
    );
    let final_text = fresh.ok("read_screen", json!({})).text();
    assert!(
        final_text.contains("Submitted: Katherine Johnson / katherine@example.com"),
        "warm replay did not update form: {final_text}"
    );
}
