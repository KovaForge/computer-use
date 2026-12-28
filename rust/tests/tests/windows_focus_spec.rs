//! Multi-window visibility and switching (`windows` + `focus_window`):
//! - `windows` (`Effect::Look`, `readOnlyHint: true`) lists open windows with
//!   stable monotonic ids, app ids, titles, and `(front)` marker.
//! - `focus_window` (`Effect::Input`, `screenshot` default `false`) resolves a
//!   window by `id`, `app`, and/or `title`, enforces `Admit::allows` on the
//!   target window's app so `allow` limits cannot be bypassed, and raises it.
//! - `focus_window` works as a `batch` action and records semantic `app`/`title`
//!   in session recordings for workflow replay.
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec195/mod.rs"]
mod spec195;
#[path = "../spec31/mod.rs"]
mod spec31;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use adapters::workflows::WorkflowStore;
use domain::limits::{Action as LimitAction, Allow, Limits, Refusal as LimitRefusal};
use ports::{
    Action, AppCommand, BoxFuture, Launched, Png, Screen, ScreenError, WindowInfo, Workflows,
};
use serde_json::{Map, Value, json};
use spec31::{BLUE, GREEN, Image, ORANGE, PURPLE, World, assert_refused};
use spec194::WORKFLOW_FILE;
use tools::{Admit, CallError, Content, Recording, Registry, Settle, ToolOutput};

const NOTES: (spec31::Rgb, spec31::Rgb) = (GREEN, BLUE);
const PAINT: (spec31::Rgb, spec31::Rgb) = (ORANGE, PURPLE);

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

struct MockWindowScreen {
    windows: Mutex<Vec<WindowInfo>>,
    focused: Mutex<Vec<u64>>,
}

impl MockWindowScreen {
    fn new(windows: Vec<WindowInfo>) -> Self {
        Self {
            windows: Mutex::new(windows),
            focused: Mutex::new(Vec::new()),
        }
    }

    fn focused_ids(&self) -> Vec<u64> {
        self.focused.lock().unwrap().clone()
    }
}

impl Screen for MockWindowScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async { Ok(Png(spec195::fake::picture_png(0, false))) })
    }

    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }

    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Ok(Launched::Window { pid: 1 }) })
    }

    fn front_app(&self) -> BoxFuture<'_, Option<String>> {
        let app = self
            .windows
            .lock()
            .unwrap()
            .iter()
            .find(|w| w.front)
            .and_then(|w| w.app.clone());
        Box::pin(async move { app })
    }

    fn windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, ScreenError>> {
        let list = self.windows.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }

    fn focus_window(&self, id: u64) -> BoxFuture<'_, Result<(), ScreenError>> {
        let mut windows = self.windows.lock().unwrap();
        let Some(pos) = windows.iter().position(|w| w.id == id) else {
            return Box::pin(
                async move { Err(ScreenError(format!("no open window with id {id}"))) },
            );
        };
        for w in windows.iter_mut() {
            w.front = false;
        }
        let mut win = windows.remove(pos);
        win.front = true;
        windows.push(win);
        self.focused.lock().unwrap().push(id);
        Box::pin(async { Ok(()) })
    }
}

struct MockWindowSession {
    screen: Arc<MockWindowScreen>,
    limits: Mutex<Limits>,
    recording: Recording,
    store: WorkflowStore,
    _root: tempfile::TempDir,
}

impl MockWindowSession {
    fn new(windows: Vec<WindowInfo>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let store = WorkflowStore::new(root.path().join("workflows"));
        Self {
            screen: Arc::new(MockWindowScreen::new(windows)),
            limits: Mutex::new(Limits::none()),
            recording: Recording::new(),
            store,
            _root: root,
        }
    }

    fn allow_apps(&self, apps: &[&str]) {
        let allow = Allow {
            apps: Some(apps.iter().map(|s| (*s).to_owned()).collect()),
            ..Allow::default()
        };
        *self.limits.lock().unwrap() = Limits::set(&allow, SystemTime::now());
    }

    async fn call(&self, tool: &str, args: Value) -> Result<ToolOutput, CallError> {
        Registry::builtin().call(self, tool, object(args)).await
    }
}

impl Admit for MockWindowSession {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        let screen = self.screen.clone() as Arc<dyn Screen>;
        Box::pin(async move { Ok(screen) })
    }

    fn allows(&self, action: LimitAction<'_>) -> Result<(), LimitRefusal> {
        self.limits.lock().unwrap().check(action, SystemTime::now())
    }

    fn recording(&self) -> Option<&Recording> {
        Some(&self.recording)
    }

    fn workflows(&self) -> Option<&dyn Workflows> {
        Some(&self.store)
    }

    fn settle(&self) -> Settle {
        Settle {
            interval: Duration::from_millis(5),
            limit: Duration::from_millis(50),
        }
    }
}

fn sample_windows() -> Vec<WindowInfo> {
    vec![
        WindowInfo {
            id: 1,
            app_id: "chromium".to_owned(),
            app: Some("browser".to_owned()),
            title: "Docs — Chromium".to_owned(),
            front: false,
        },
        WindowInfo {
            id: 2,
            app_id: "chromium".to_owned(),
            app: Some("browser".to_owned()),
            title: "Mail — Chromium".to_owned(),
            front: false,
        },
        WindowInfo {
            id: 3,
            app_id: "foot".to_owned(),
            app: Some("foot".to_owned()),
            title: "shell".to_owned(),
            front: true,
        },
    ]
}

#[tokio::test]
async fn windows_lists_empty_and_populated_windows() {
    let empty = MockWindowSession::new(Vec::new());
    let out = empty.call("windows", json!({})).await.unwrap();
    assert!(!out.is_error, "{out:?}");
    assert_eq!(texts(&out), ["No open windows."]);

    let s = MockWindowSession::new(sample_windows());
    let out = s.call("windows", json!({})).await.unwrap();
    assert!(!out.is_error, "{out:?}");
    let body = texts(&out).join("\n");
    assert_eq!(
        body,
        "[1] chromium \"Docs — Chromium\"\n\
         [2] chromium \"Mail — Chromium\"\n\
         [3] foot \"shell\" (front)"
    );
}

#[tokio::test]
async fn focus_window_resolves_disambiguates_and_validates() {
    let s = MockWindowSession::new(sample_windows());

    // Empty selector returns a clean tool error.
    let missing = s.call("focus_window", json!({})).await.unwrap();
    assert!(missing.is_error, "{missing:?}");

    // Bad argument types are protocol InvalidArguments errors.
    for bad in [
        json!({"id": 0}),
        json!({"id": "1"}),
        json!({"app": ""}),
        json!({"app": 42}),
        json!({"title": ""}),
        json!({"title": false}),
    ] {
        let Err(err) = s.call("focus_window", bad.clone()).await else {
            panic!("expected invalid args for {bad}");
        };
        assert!(matches!(err, CallError::InvalidArguments(_)), "{err}");
    }

    // Ambiguous app matches two Chromium windows.
    let ambig = s
        .call("focus_window", json!({"app": "browser"}))
        .await
        .unwrap();
    assert!(ambig.is_error, "{ambig:?}");
    assert!(
        texts(&ambig).join("\n").contains("Multiple windows match"),
        "{ambig:?}"
    );
    assert!(s.screen.focused_ids().is_empty());

    // Combined app + title disambiguates cleanly (matching `app == "browser"`).
    let mail = s
        .call("focus_window", json!({"app": "browser", "title": "mail"}))
        .await
        .unwrap();
    assert!(!mail.is_error, "{mail:?}");
    assert_eq!(s.screen.focused_ids(), [2]);

    // Exact app_id substring and title matching.
    let foot = s
        .call("focus_window", json!({"app": "foot"}))
        .await
        .unwrap();
    assert!(!foot.is_error, "{foot:?}");
    assert_eq!(s.screen.focused_ids(), [2, 3]);

    // Missing id reports clear error.
    let no_id = s.call("focus_window", json!({"id": 99})).await.unwrap();
    assert!(no_id.is_error, "{no_id:?}");
    assert!(
        texts(&no_id)
            .join("\n")
            .contains("No open window with id 99"),
        "{no_id:?}"
    );

    // Valid id focuses window 1.
    let by_id = s.call("focus_window", json!({"id": 1})).await.unwrap();
    assert!(!by_id.is_error, "{by_id:?}");
    assert_eq!(s.screen.focused_ids(), [2, 3, 1]);
}

#[tokio::test]
async fn focus_window_enforces_app_limits_on_target_window() {
    let s = MockWindowSession::new(sample_windows());
    // `foot` is in front; allow ONLY `foot`.
    s.allow_apps(&["foot"]);

    // Focusing disallowed `browser` by app+title OR by id MUST be refused.
    let by_app = s
        .call("focus_window", json!({"app": "browser", "title": "Docs"}))
        .await
        .unwrap();
    assert!(by_app.is_error, "{by_app:?}");
    let by_app_text = texts(&by_app).join("\n").to_lowercase();
    assert!(
        by_app_text.contains("browser") && by_app_text.contains("ask the user"),
        "{by_app:?}"
    );

    let by_id = s.call("focus_window", json!({"id": 1})).await.unwrap();
    assert!(by_id.is_error, "{by_id:?}");
    let by_id_text = texts(&by_id).join("\n").to_lowercase();
    assert!(
        by_id_text.contains("browser") && by_id_text.contains("ask the user"),
        "{by_id:?}"
    );

    assert!(
        s.screen.focused_ids().is_empty(),
        "disallowed window must never be focused"
    );

    // Focusing the allowed `foot` window still succeeds.
    let allowed = s
        .call("focus_window", json!({"app": "foot"}))
        .await
        .unwrap();
    assert!(!allowed.is_error, "{allowed:?}");
    assert_eq!(s.screen.focused_ids(), [3]);
}

#[tokio::test]
async fn focus_window_records_semantic_app_and_title_and_replays_in_workflow() {
    let s = MockWindowSession::new(sample_windows());

    // Calling by volatile id records semantic app + title instead of id.
    let step1 = s
        .call("focus_window", json!({"id": 2, "screenshot": false}))
        .await
        .unwrap();
    assert!(!step1.is_error, "{step1:?}");
    assert!(texts(&step1)[0].ends_with(" (step 1)"), "{step1:?}");

    // Calling by explicit semantic `app` keeps it as given.
    let step2 = s
        .call("focus_window", json!({"app": "foot", "screenshot": false}))
        .await
        .unwrap();
    assert!(!step2.is_error, "{step2:?}");
    assert!(texts(&step2)[0].ends_with(" (step 2)"), "{step2:?}");

    let recorded = s.recording.steps();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].tool, "focus_window");
    assert!(
        recorded[0].arguments.get("id").is_none(),
        "volatile id must not be recorded: {:?}",
        recorded[0].arguments
    );
    assert_eq!(recorded[0].arguments.get("app"), Some(&json!("browser")));
    assert_eq!(
        recorded[0].arguments.get("title"),
        Some(&json!("Mail — Chromium"))
    );
    assert_eq!(recorded[1].arguments.get("app"), Some(&json!("foot")));

    // Save and verify workflow.json + replay.
    let saved = s
        .call(
            "save_workflow",
            json!({
                "name": "switch-windows",
                "description": "Switches between mail and terminal.",
            }),
        )
        .await
        .unwrap();
    assert!(!saved.is_error, "{saved:?}");

    let doc_bytes = s
        .store
        .read(
            &domain::workflows::WorkflowName::parse("switch-windows").unwrap(),
            WORKFLOW_FILE,
        )
        .unwrap()
        .unwrap();
    let doc: Value = serde_json::from_slice(&doc_bytes).unwrap();
    assert_eq!(
        doc["steps"],
        json!([
            {"tool": "focus_window", "arguments": {"app": "browser", "title": "Mail — Chromium"}},
            {"tool": "focus_window", "arguments": {"app": "foot"}},
        ])
    );

    let before = s.screen.focused_ids().len();
    let replayed = s
        .call("run_workflow", json!({"name": "switch-windows"}))
        .await
        .unwrap();
    assert!(!replayed.is_error, "{replayed:?}");
    assert_eq!(s.screen.focused_ids()[before..], [2, 3]);
}

#[tokio::test]
async fn batch_validates_and_runs_focus_window_steps() {
    let s = MockWindowSession::new(sample_windows());

    // Empty focus_window step in batch is rejected before any step runs.
    let bad = s
        .call(
            "batch",
            json!({
                "steps": [
                    {"action": "focus_window", "app": "foot"},
                    {"action": "focus_window"}
                ],
                "screenshot": false
            }),
        )
        .await
        .expect_err("empty focus_window batch step must fail validation");
    assert!(matches!(bad, CallError::InvalidArguments(_)), "{bad}");
    assert!(s.screen.focused_ids().is_empty());

    // Valid batch runs focus_window steps in order.
    let ok = s
        .call(
            "batch",
            json!({
                "steps": [
                    {"action": "focus_window", "app": "browser", "title": "Docs"},
                    {"action": "focus_window", "app": "foot"}
                ],
                "screenshot": false
            }),
        )
        .await
        .unwrap();
    assert!(!ok.is_error, "{ok:?}");
    assert_eq!(s.screen.focused_ids(), [1, 3]);
}

/// Extracts the numeric window id from a `windows` output line matching `needle`.
fn window_id_for(listing: &str, needle: &str) -> u64 {
    listing
        .lines()
        .find(|line| line.contains(needle))
        .and_then(|line| line.strip_prefix('['))
        .and_then(|rest| rest.split_once(']'))
        .and_then(|(id, _)| id.parse().ok())
        .unwrap_or_else(|| panic!("no window line containing {needle:?} in:\n{listing}"))
}

#[test]
fn compositor_lists_switches_enforces_limits_and_batches_windows() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");

    // Check tools/list metadata: both before `batch`, readOnlyHint correct.
    let tools = agent.shim.tools();
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    let win_pos = names.iter().position(|n| *n == "windows").unwrap();
    let focus_pos = names.iter().position(|n| *n == "focus_window").unwrap();
    let batch_pos = names.iter().position(|n| *n == "batch").unwrap();
    assert!(win_pos < batch_pos && focus_pos < batch_pos, "{names:?}");
    assert_eq!(tools[win_pos]["annotations"]["readOnlyHint"], json!(true));
    assert_eq!(
        tools[focus_pos]["annotations"]["readOnlyHint"],
        json!(false)
    );
    assert_eq!(
        tools[focus_pos]["inputSchema"]["properties"]["screenshot"]["default"],
        json!(false)
    );

    // No windows yet.
    let initial = agent.shim.ok("windows", json!({}));
    assert!(
        initial.text().contains("No open windows"),
        "{}",
        initial.raw
    );

    // Launch two distinct apps (`notes` then `paint`; `paint` is in front).
    let (r1, notes) = agent.try_launch(&world.env, "notes", NOTES, &["--app-id", "notes-app"]);
    assert!(!r1.is_error(), "{}", r1.raw);
    assert!(
        notes
            .log
            .wait_for(|e| e.iter().any(|e| e["event"] == "ready"))
    );

    let (r2, paint) = agent.try_launch(&world.env, "paint", PAINT, &["--app-id", "paint-app"]);
    assert!(!r2.is_error(), "{}", r2.raw);
    assert!(
        paint
            .log
            .wait_for(|e| e.iter().any(|e| e["event"] == "ready"))
    );
    assert!(spec31::wait_until(spec31::TIMEOUT, || {
        agent.shim.screenshot().shows(PAINT)
    }));

    let list1 = agent.shim.ok("windows", json!({})).text();
    let notes_id = window_id_for(&list1, "notes-app");
    let paint_id = window_id_for(&list1, "paint-app");
    assert!(notes_id >= 1 && paint_id > notes_id, "{list1}");
    assert!(
        list1
            .lines()
            .any(|l| l.contains("paint-app") && l.ends_with("(front)")),
        "paint must be front:\n{list1}"
    );
    assert!(
        list1
            .lines()
            .any(|l| l.contains("notes-app") && !l.ends_with("(front)")),
        "notes must not be front:\n{list1}"
    );

    // Ambiguous title ("test app" is shared by both hc-test-app windows).
    let ambig = agent
        .shim
        .call("focus_window", json!({"title": "test app"}));
    assert!(ambig.is_error(), "{}", ambig.raw);
    assert!(agent.shim.screenshot().shows(PAINT));

    // Switch to `notes` by app name with `screenshot: true`.
    let switched = agent
        .shim
        .ok("focus_window", json!({"app": "notes", "screenshot": true}));
    let shot = Image::from_result(&switched.raw["result"]);
    assert!(shot.shows(NOTES), "expected NOTES screenshot, got {shot:?}");

    // Stable IDs preserved; `notes` is now `(front)`.
    let list2 = agent.shim.ok("windows", json!({})).text();
    assert_eq!(window_id_for(&list2, "notes-app"), notes_id);
    assert_eq!(window_id_for(&list2, "paint-app"), paint_id);
    assert!(
        list2
            .lines()
            .any(|l| l.contains("notes-app") && l.ends_with("(front)")),
        "notes must now be front:\n{list2}"
    );

    // Input now lands in `notes`, not `paint`.
    let paint_before = paint.log.inputs().len();
    agent.click_reaches(&notes);
    assert_eq!(paint.log.inputs().len(), paint_before);

    // Switch back to `paint` by numeric id, then back to `notes` via `batch`.
    let back = agent
        .shim
        .ok("focus_window", json!({"id": paint_id, "screenshot": true}));
    assert!(Image::from_result(&back.raw["result"]).shows(PAINT));

    let notes_before = notes.log.inputs().len();
    let batched = agent.shim.ok(
        "batch",
        json!({
            "steps": [
                {"action": "focus_window", "app": "notes-app", "title": "test app"},
                {"action": "click", "x": 640, "y": 400}
            ],
            "screenshot": true
        }),
    );
    assert!(
        notes
            .log
            .wait_for(|_| notes.log.inputs().len() > notes_before),
        "batched click after focus_window never reached notes: {}",
        batched.raw
    );

    // App limit enforcement: allow ONLY `notes` (which is currently in front).
    world.user_runs(&["allow", "notes"]);

    // `windows` (read-only) still succeeds.
    let list_limited = agent.shim.ok("windows", json!({}));
    assert!(list_limited.text().contains("paint-app"));

    // Focusing disallowed `paint` by app or by id MUST be refused.
    let refused_app = agent.shim.call("focus_window", json!({"app": "paint"}));
    assert_refused(&refused_app, "paint", "focus_window(app: paint)");
    let refused_id = agent.shim.call("focus_window", json!({"id": paint_id}));
    assert_refused(&refused_id, "paint", "focus_window(id: paint_id)");

    // `notes` remained in front the whole time.
    let list_after = agent.shim.ok("windows", json!({})).text();
    assert!(
        list_after
            .lines()
            .any(|l| l.contains("notes-app") && l.ends_with("(front)")),
        "notes must stay front after refused focus:\n{list_after}"
    );
}
