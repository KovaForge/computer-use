//! Regression and spec tests for:
//! - #234: secret-taint tracking across `run_workflow` -> `save_workflow`,
//!   tight `key` log redaction, and `open_url` userinfo stripping in outputs
//! - #236: `press_control` workflow recording, slot parameterization, and replay
//! - #238: modal dialog compositing over parent windows, `run_workflow` unknown
//!   keys & deduplicated stop message, `batch` singular grammar, `launch_app`
//!   schema example, and `drag` 0-based `points[i]` errors & missing-arg message
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec195/mod.rs"]
mod spec195;
#[path = "../support/mod.rs"]
mod support;

use std::fs;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use adapters::workflows::WorkflowStore;
use ports::{
    Action, AppCommand, BoxFuture, ControlTarget, Launched, OpenedPage, Png, PressedControl,
    Screen, ScreenError, WebPage, Workflows,
};
use serde_json::{Map, Value, json};
use spec194::WORKFLOW_FILE;
use spec195::fake::{FAILING_X, STOPPED, Session};
use spec195::{document, files, stopped_at};
use tools::{Admit, CallError, Content, Outcome, Recording, Registry, Settle, ToolOutput};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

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

fn dir_contains_needle(root: &Path, needle: &str) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if dir_contains_needle(&path, needle) {
                return true;
            }
        } else if let Ok(bytes) = fs::read(&path)
            && bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
        {
            return true;
        }
    }
    false
}

// ============================================================================
// #234: Secret-taint tracking on run_workflow -> save_workflow
// ============================================================================

#[tokio::test]
async fn replayed_secret_cannot_be_saved_as_fixed_and_stays_secret_kind() {
    let s = Session::new();
    let secret = "hcReplayedSecret99!";
    let doc = document(
        "login",
        &[("user", "text"), ("pw", "secret")],
        &[
            ("type", json!({"text": {"input": "user"}}), None),
            ("type", json!({"text": {"input": "pw"}}), None),
            ("key", json!({"keys": "Return"}), None),
        ],
    );
    s.put("login", files(&doc, vec![]));

    let ran = s
        .run("login", json!({"user": "ada", "pw": secret}))
        .await
        .expect("run_workflow returns ToolOutput");
    assert!(!ran.is_error, "{ran:?}");

    // Trying to save the replayed secret as `fixed` must be refused without echoing it.
    let err = s
        .call(
            "save_workflow",
            json!({
                "name": "leaked",
                "description": "Tries to fix a replayed secret.",
                "fixed": [secret],
            }),
        )
        .await
        .expect_err("replayed secret in fixed must be InvalidArguments");
    assert!(
        matches!(err, CallError::InvalidArguments(_)),
        "expected InvalidArguments, got {err:?}"
    );
    assert!(
        !err.to_string().contains(secret),
        "error message must never echo the secret: {err}"
    );
    assert!(
        !s.store()
            .names()
            .unwrap()
            .iter()
            .any(|n| n.as_str() == "leaked"),
        "refused save must not create workflow"
    );

    // Saving WITHOUT listing `secret` in `secret` must still mark it `kind: "secret"`
    // and never write the secret value to disk or downgrade it to `text`.
    let saved = s
        .call(
            "save_workflow",
            json!({
                "name": "resaved",
                "description": "Saves steps after replaying a workflow.",
            }),
        )
        .await
        .expect("save_workflow returns ToolOutput");
    assert!(!saved.is_error, "{saved:?}");
    let reply = texts(&saved).join("\n");
    assert!(!reply.contains(secret), "reply leaked secret: {reply}");
    assert!(
        reply.contains("secret_1 (secret)"),
        "replayed secret must keep kind secret: {reply}"
    );
    let bytes = s
        .store()
        .read(
            &domain::workflows::WorkflowName::parse("resaved").unwrap(),
            WORKFLOW_FILE,
        )
        .unwrap()
        .expect("resaved workflow.json exists");
    assert!(
        !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
        "saved workflow wrote replayed secret to disk"
    );
    let saved_doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        saved_doc["inputs"],
        json!([
            {"name": "text_1", "kind": "text"},
            {"name": "secret_1", "kind": "secret"},
        ])
    );
    assert_eq!(
        saved_doc["steps"][1]["arguments"],
        json!({"text": {"input": "secret_1"}})
    );
}

// ============================================================================
// #234: `key` log redaction tightening (ctrl+<secret>, xf86<secret>, f<digits>)
// ============================================================================

#[tokio::test]
async fn key_log_redacts_secret_payloads_after_modifiers_and_xf86_or_f_prefixes() {
    let s = Session::new();
    let secrets = [
        "ctrl+MySecret123",
        "alt+HunterTwo",
        "ctrl+secret+a",
        "xf86MySecret99",
        "XF86MySecret99",
        "ctrl+xf86Secret99",
        "f987654",
        "F25",
        "f0",
    ];
    for combo in secrets {
        let _ = s.call("key", json!({"keys": combo})).await;
        let last = s.logged().pop().expect("logged call");
        assert_eq!(last.tool, "key");
        let flat = serde_json::to_string(&last.arguments).unwrap();
        assert!(
            !flat.contains("Secret")
                && !flat.contains("Hunter")
                && !flat.contains("987654")
                && !flat.contains("secret")
                && !flat.contains("F25")
                && !flat.contains("f0"),
            "key {combo:?} leaked into log: {flat}"
        );
        let logged_keys = last
            .arguments
            .as_ref()
            .and_then(|a| a.get("keys"))
            .expect("keys field");
        assert!(
            logged_keys.is_object() && logged_keys.get("characters").is_some(),
            "key {combo:?} must be logged as character count, got {logged_keys}"
        );
    }

    // Legitimate shortcuts and named non-character keys remain preserved in full.
    let safe = [
        "ctrl+a",
        "ctrl+shift+t",
        "ctrl++",
        "alt+Left",
        "super+Return",
        "shift+Tab",
        "F12",
        "F24",
        "XF86AudioRaiseVolume",
        "ctrl+XF86AudioMute",
    ];
    for combo in safe {
        let _ = s.call("key", json!({"keys": combo})).await;
        let last = s.logged().pop().expect("logged call");
        assert_eq!(
            last.arguments.as_ref().and_then(|a| a.get("keys")),
            Some(&json!(combo)),
            "safe shortcut {combo:?} should be preserved in log"
        );
    }
}

// ============================================================================
// #234: `open_url` redacts embedded userinfo@ from tool output text
// ============================================================================

struct UrlEchoScreen {
    fail: bool,
}

impl Screen for UrlEchoScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async { Ok(Png(spec195::fake::picture_png(0, false))) })
    }
    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }
    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Ok(Launched::Window { pid: 1 }) })
    }
    fn open_page(&self, page: WebPage) -> BoxFuture<'_, Result<OpenedPage, ScreenError>> {
        let fail = self.fail;
        Box::pin(async move {
            if fail {
                Err(ScreenError("connection refused".to_owned()))
            } else {
                Ok(OpenedPage {
                    url: page.url,
                    title: "Login".to_owned(),
                    loaded: true,
                })
            }
        })
    }
}

struct SimpleAdmit(Arc<dyn Screen>);

impl Admit for SimpleAdmit {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        let screen = self.0.clone();
        Box::pin(async move { Ok(screen) })
    }
}

#[tokio::test]
async fn open_url_strips_embedded_credentials_from_success_and_error_output() {
    let secret = "hcUrlPass42!";
    let url = format!("https://ada:{secret}@example.com:8443/reset?t=1#frag");

    for fail in [false, true] {
        let session = SimpleAdmit(Arc::new(UrlEchoScreen { fail }));
        let out = Registry::builtin()
            .call(
                &session,
                "open_url",
                object(json!({"url": url, "screenshot": false})),
            )
            .await
            .expect("ToolOutput");
        assert_eq!(out.is_error, fail);
        let text = texts(&out).join(" ");
        assert!(
            !text.contains(secret) && !text.contains("ada:"),
            "open_url (fail={fail}) echoed credentials in output: {text}"
        );
        assert!(
            text.contains("https://example.com:8443/reset?t=1#frag"),
            "open_url (fail={fail}) must still show sanitized URL: {text}"
        );
    }

    // An `@` in the path (not authority) stays intact.
    let session = SimpleAdmit(Arc::new(UrlEchoScreen { fail: false }));
    let path_at = "https://example.com/@ada/profile";
    let out = Registry::builtin()
        .call(
            &session,
            "open_url",
            object(json!({"url": path_at, "screenshot": false})),
        )
        .await
        .expect("ToolOutput");
    assert!(!out.is_error);
    assert!(
        texts(&out).join(" ").contains(path_at),
        "path @ must not be stripped: {out:?}"
    );
}

// ============================================================================
// #236: `press_control` workflow recording, parameterization, and replay
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
struct ControlCall {
    target: ControlTarget,
    text: Option<String>,
    enter: bool,
}

struct ControlScreen {
    calls: Mutex<Vec<ControlCall>>,
}

impl ControlScreen {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<ControlCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl Screen for ControlScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async { Ok(Png(spec195::fake::picture_png(0, false))) })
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
        self.calls.lock().unwrap().push(ControlCall {
            target: target.clone(),
            text,
            enter,
        });
        Box::pin(async move {
            Ok(PressedControl {
                summary: format!("Activated {target:?}."),
                canonical_name: None,
            })
        })
    }
}

struct ControlSession {
    screen: Arc<ControlScreen>,
    recording: Recording,
    store: WorkflowStore,
    root: tempfile::TempDir,
}

impl ControlSession {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let store = WorkflowStore::new(root.path().join("workflows"));
        Self {
            screen: Arc::new(ControlScreen::new()),
            recording: Recording::new(),
            store,
            root,
        }
    }

    async fn call(&self, tool: &str, args: Value) -> Result<ToolOutput, CallError> {
        Registry::builtin().call(self, tool, object(args)).await
    }
}

impl Admit for ControlSession {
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
        Settle {
            interval: Duration::from_millis(5),
            limit: Duration::from_millis(50),
        }
    }
}

#[tokio::test]
async fn press_control_is_recorded_parameterized_and_replayed_in_workflows() {
    let s = ControlSession::new();
    let email = "ada@example.com";
    let secret = "hcCtrlSecret77!";

    let step1 = s
        .call(
            "press_control",
            json!({"name": "Email", "text": email, "screenshot": false}),
        )
        .await
        .unwrap();
    let step2 = s
        .call(
            "press_control",
            json!({"name": "Password", "text": secret, "enter": true, "screenshot": false}),
        )
        .await
        .unwrap();
    let step3 = s
        .call(
            "press_control",
            json!({"name": "Submit", "screenshot": false}),
        )
        .await
        .unwrap();

    assert!(texts(&step1)[0].ends_with(" (step 1)"), "{step1:?}");
    assert!(texts(&step2)[0].ends_with(" (step 2)"), "{step2:?}");
    assert!(texts(&step3)[0].ends_with(" (step 3)"), "{step3:?}");

    let recorded = s.recording.steps();
    assert_eq!(recorded.len(), 3);
    assert!(recorded.iter().all(|st| st.tool == "press_control"));
    assert!(
        recorded.iter().all(|st| st.reference.is_none()),
        "press_control targets by accessibility id/name and needs no pixel reference"
    );

    let saved = s
        .call(
            "save_workflow",
            json!({
                "name": "a11y-login",
                "description": "Logs in using press_control.",
                "secret": [secret],
                "inputs": [
                    {"text": email, "name": "email", "description": "account email"},
                ],
            }),
        )
        .await
        .unwrap();
    assert!(!saved.is_error, "{saved:?}");
    let reply = texts(&saved).join("\n");
    assert!(!reply.contains(email) && !reply.contains(secret), "{reply}");
    assert!(
        reply.contains("email (text: \"account email\"), secret_1 (secret)"),
        "{reply}"
    );
    assert!(!dir_contains_needle(s.root.path(), email));
    assert!(!dir_contains_needle(s.root.path(), secret));

    let doc_bytes = s
        .store
        .read(
            &domain::workflows::WorkflowName::parse("a11y-login").unwrap(),
            WORKFLOW_FILE,
        )
        .unwrap()
        .unwrap();
    let doc: Value = serde_json::from_slice(&doc_bytes).unwrap();
    assert_eq!(
        doc["steps"],
        json!([
            {"tool": "press_control", "arguments": {"name": "Email", "text": {"input": "email"}}},
            {"tool": "press_control", "arguments": {"name": "Password", "text": {"input": "secret_1"}, "enter": true}},
            {"tool": "press_control", "arguments": {"name": "Submit"}},
        ])
    );

    // Replay with new values.
    let before = s.screen.calls().len();
    let new_secret = "hcReplayedCtrlSecret88!";
    let ran = s
        .call(
            "run_workflow",
            json!({
                "name": "a11y-login",
                "inputs": {"email": "grace@example.com", "secret_1": new_secret},
            }),
        )
        .await
        .unwrap();
    assert!(!ran.is_error, "{ran:?}");
    assert_eq!(
        s.screen.calls()[before..],
        [
            ControlCall {
                target: ControlTarget::Name("Email".to_owned()),
                text: Some("grace@example.com".to_owned()),
                enter: false,
            },
            ControlCall {
                target: ControlTarget::Name("Password".to_owned()),
                text: Some(new_secret.to_owned()),
                enter: true,
            },
            ControlCall {
                target: ControlTarget::Name("Submit".to_owned()),
                text: None,
                enter: false,
            },
        ]
    );

    // Fixed press_control text writes literally, while replayed secret remains tainted.
    let fixed_err = s
        .call(
            "save_workflow",
            json!({
                "name": "try-fix-ctrl-secret",
                "description": "Tries to fix replayed press_control secret.",
                "from_step": 4,
                "fixed": [new_secret],
            }),
        )
        .await
        .expect_err("replayed press_control secret cannot be fixed");
    assert!(matches!(fixed_err, CallError::InvalidArguments(_)));
    assert!(!fixed_err.to_string().contains(new_secret));

    let fixed_ok = s
        .call(
            "save_workflow",
            json!({
                "name": "fixed-email",
                "description": "Fixes email but keeps secret tainted.",
                "from_step": 4,
                "fixed": ["grace@example.com"],
            }),
        )
        .await
        .unwrap();
    assert!(!fixed_ok.is_error, "{fixed_ok:?}");
    let doc_bytes = s
        .store
        .read(
            &domain::workflows::WorkflowName::parse("fixed-email").unwrap(),
            WORKFLOW_FILE,
        )
        .unwrap()
        .unwrap();
    let doc: Value = serde_json::from_slice(&doc_bytes).unwrap();
    assert_eq!(
        doc["steps"][0]["arguments"],
        json!({"name": "Email", "text": "grace@example.com"})
    );
    assert_eq!(
        doc["inputs"],
        json!([{"name": "secret_1", "kind": "secret"}])
    );
    assert!(!dir_contains_needle(s.root.path(), new_secret));
}

// ============================================================================
// #238: run_workflow unknown keys & deduplicated stop message
// ============================================================================

#[tokio::test]
async fn run_workflow_rejects_unknown_keys() {
    let s = Session::new();
    let doc = document("w", &[], &[("key", json!({"keys": "Tab"}), None)]);
    s.put("w", files(&doc, vec![]));

    let err = s
        .call("run_workflow", json!({"name": "w", "extra": true}))
        .await
        .expect_err("unknown key must be rejected");
    assert!(
        matches!(&err, CallError::InvalidArguments(why) if why.contains("extra")),
        "expected InvalidArguments mentioning extra, got {err:?}"
    );
    assert!(s.screen.done().is_empty(), "nothing should run");
    assert_eq!(s.logged()[0].result, Outcome::Invalid);
}

#[tokio::test]
async fn run_workflow_stopped_mid_run_does_not_duplicate_stop_message() {
    let s = Session::new();
    let doc = document(
        "w",
        &[],
        &[
            ("key", json!({"keys": "a"}), None),
            ("key", json!({"keys": "b"}), None),
            ("key", json!({"keys": "c"}), None),
        ],
    );
    s.put("w", files(&doc, vec![]));
    // Admission 1: run_workflow, 2: step 1, 3: step 2 (stopped).
    s.stop_from(3);

    let out = s
        .call("run_workflow", json!({"name": "w"}))
        .await
        .expect("ToolOutput");
    assert!(out.is_error, "{out:?}");
    assert_eq!(
        out.content,
        vec![Content::Text(stopped_at("w", 2, 3, "key", STOPPED))],
        "stopped run_workflow must not append a second refused screenshot/stop block"
    );
    assert_eq!(s.logged_tools(), ["key", "key", "run_workflow"]);
}

// ============================================================================
// #238: batch singular grammar, launch_app schema example, drag errors
// ============================================================================

#[tokio::test]
async fn batch_uses_singular_grammar_when_one_step_remains() {
    let s = Session::new();
    let one_left = s
        .call(
            "batch",
            json!({
                "steps": [
                    {"action": "click", "x": FAILING_X, "y": 10},
                    {"action": "key", "keys": "a"},
                ],
                "screenshot": false,
            }),
        )
        .await
        .unwrap();
    assert!(one_left.is_error);
    let text = texts(&one_left).join("\n");
    assert!(
        text.contains("The 1 step after step 1 wasn't run."),
        "expected singular grammar, got: {text}"
    );

    let two_left = s
        .call(
            "batch",
            json!({
                "steps": [
                    {"action": "click", "x": FAILING_X, "y": 10},
                    {"action": "key", "keys": "a"},
                    {"action": "key", "keys": "b"},
                ],
                "screenshot": false,
            }),
        )
        .await
        .unwrap();
    assert!(two_left.is_error);
    let text = texts(&two_left).join("\n");
    assert!(
        text.contains("The 2 steps after step 1 weren't run."),
        "expected plural grammar, got: {text}"
    );
}

#[test]
fn launch_app_schema_example_uses_pinta_not_chromium() {
    let spec = Registry::builtin()
        .list()
        .into_iter()
        .find(|t| t.name == "launch_app")
        .expect("launch_app exists");
    let app_desc = spec.input_schema["properties"]["app"]["description"]
        .as_str()
        .expect("app description");
    assert!(
        app_desc.contains("pinta") && !app_desc.to_lowercase().contains("chromium"),
        "launch_app example should suggest pinta, not chromium: {app_desc}"
    );
}

#[tokio::test]
async fn drag_uses_zero_based_points_indices_and_mentions_points_when_empty() {
    let s = Session::new();

    let empty = s.call("drag", json!({})).await.expect_err("empty drag");
    let msg = empty.to_string();
    assert!(
        msg.contains("points") && msg.contains("x1"),
        "empty drag error should mention both endpoints and points: {msg}"
    );

    let bad0 = s
        .call("drag", json!({"points": [[10, -5], [30, 40]]}))
        .await
        .expect_err("bad points[0]");
    assert!(
        bad0.to_string().contains("points[0]"),
        "expected 0-based points[0]: {bad0}"
    );

    let bad1 = s
        .call("drag", json!({"points": [[10, 20], [30]]}))
        .await
        .expect_err("bad points[1]");
    assert!(
        bad1.to_string().contains("points[1]"),
        "expected 0-based points[1]: {bad1}"
    );
}

// ============================================================================
// #238: Compositor keeps parent window mapped behind centered modal dialogs
// ============================================================================

struct ModalClient {
    compositor: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    wm: xdg_wm_base::XdgWmBase,
    parent_configured: bool,
    parent_size: (i32, i32),
    dialog_configured: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ModalClient {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ModalClient {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, bool> for ModalClient {
    fn event(
        state: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        is_dialog: &bool,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            if *is_dialog {
                state.dialog_configured = true;
            } else {
                state.parent_configured = true;
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, bool> for ModalClient {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        is_dialog: &bool,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event
            && !*is_dialog
            && width > 0
            && height > 0
        {
            state.parent_size = (width, height);
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for ModalClient {
    fn event(
        _: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            buffer.destroy();
        }
    }
}

delegate_noop!(ModalClient: wl_compositor::WlCompositor);
delegate_noop!(ModalClient: ignore wl_surface::WlSurface);
delegate_noop!(ModalClient: ignore wl_shm::WlShm);
delegate_noop!(ModalClient: wl_shm_pool::WlShmPool);

fn fill_surface(
    shm: &wl_shm::WlShm,
    surface: &wl_surface::WlSurface,
    width: i32,
    height: i32,
    [r, g, b]: [u8; 3],
    qh: &QueueHandle<ModalClient>,
) {
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        pixels.extend([b, g, r, 0xff]);
    }
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&pixels).unwrap();
    let pool = shm.create_pool(file.as_fd(), pixels.len() as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wl_shm::Format::Xrgb8888,
        qh,
        (),
    );
    pool.destroy();
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, width, height);
    surface.commit();
}

#[test]
fn modal_dialog_composites_centered_over_parent_window() {
    const RED: [u8; 3] = [0xd0, 0x20, 0x20];
    const BLUE: [u8; 3] = [0x20, 0x40, 0xd0];

    let env = support::Env::new();
    let _daemon = support::Daemon::start(&env);
    let mut shim = support::agent(&env);

    // Connect a Wayland client directly to session 1's screen socket.
    let socket = env.screen_socket(1);
    let stream = UnixStream::connect(&socket).expect("connect to screen socket");
    let conn = Connection::from_socket(stream).expect("Wayland connection");
    let (globals, mut queue) = registry_queue_init::<ModalClient>(&conn).expect("registry");
    let qh = queue.handle();
    let mut client = ModalClient {
        compositor: globals.bind(&qh, 4..=6, ()).unwrap(),
        shm: globals.bind(&qh, 1..=1, ()).unwrap(),
        wm: globals.bind(&qh, 1..=6, ()).unwrap(),
        parent_configured: false,
        parent_size: (1280, 800),
        dialog_configured: false,
    };

    // 1. Open full-screen RED parent window.
    let parent_surface = client.compositor.create_surface(&qh, ());
    let parent_xdg = client.wm.get_xdg_surface(&parent_surface, &qh, false);
    let parent_top = parent_xdg.get_toplevel(&qh, false);
    parent_top.set_title("Parent Window".to_owned());
    parent_surface.commit();
    while !client.parent_configured {
        queue.blocking_dispatch(&mut client).unwrap();
    }
    let (pw, ph) = client.parent_size;
    fill_surface(&client.shm, &parent_surface, pw, ph, RED, &qh);
    conn.flush().unwrap();

    let wait_pixel = |shim: &mut support::Shim, x: u32, y: u32, want: [u8; 3]| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let shot = shim.screenshot();
            if shot.pixel(x, y) == want {
                return shot;
            }
            assert!(
                Instant::now() < deadline,
                "pixel ({x},{y}) was {:?}, expected {want:?}",
                shot.pixel(x, y)
            );
            thread::sleep(Duration::from_millis(25));
        }
    };

    wait_pixel(&mut shim, 640, 400, RED);

    // 2. Open a 400x240 BLUE child modal dialog with `set_parent(Some(&parent_top))`.
    let dialog_surface = client.compositor.create_surface(&qh, ());
    let dialog_xdg = client.wm.get_xdg_surface(&dialog_surface, &qh, true);
    let dialog_top = dialog_xdg.get_toplevel(&qh, true);
    dialog_top.set_title("Save Dialog".to_owned());
    dialog_top.set_parent(Some(&parent_top));
    dialog_surface.commit();
    while !client.dialog_configured {
        queue.blocking_dispatch(&mut client).unwrap();
    }
    fill_surface(&client.shm, &dialog_surface, 400, 240, BLUE, &qh);
    conn.flush().unwrap();

    // Center must show the BLUE dialog, while corners still show the RED parent!
    let shot = wait_pixel(&mut shim, 640, 400, BLUE);
    assert_eq!(shot.pixel(20, 20), RED, "parent top-left must stay visible");
    assert_eq!(
        shot.pixel(1260, 780),
        RED,
        "parent bottom-right must stay visible"
    );
    // Centered 400x240 on 1280x800 occupies x=440..840, y=280..520.
    assert_eq!(shot.pixel(445, 285), BLUE, "dialog top-left inside center");
    assert_eq!(shot.pixel(430, 270), RED, "just outside dialog is parent");

    // 3. Closing the dialog returns full control and RED pixels to the center.
    dialog_top.destroy();
    dialog_xdg.destroy();
    dialog_surface.destroy();
    conn.flush().unwrap();

    wait_pixel(&mut shim, 640, 400, RED);
}

// ============================================================================
// #251: `run_workflow` settle defers CPU PNG decoding until bytes differ
// ============================================================================

struct HeaderOnlyPngScreen {
    bytes: Vec<u8>,
    looks: std::sync::atomic::AtomicUsize,
}

impl Screen for HeaderOnlyPngScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        self.looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let bytes = self.bytes.clone();
        Box::pin(async move { Ok(Png(bytes)) })
    }
    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }
    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Ok(Launched::Window { pid: 1 }) })
    }
}

struct HeaderOnlySession {
    screen: Arc<HeaderOnlyPngScreen>,
    store: WorkflowStore,
    _root: tempfile::TempDir,
}

impl Admit for HeaderOnlySession {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        let screen = self.screen.clone() as Arc<dyn Screen>;
        Box::pin(async move { Ok(screen) })
    }
    fn workflows(&self) -> Option<&dyn Workflows> {
        Some(&self.store)
    }
    fn settle(&self) -> Settle {
        Settle {
            interval: Duration::from_millis(10),
            limit: Duration::from_millis(300),
        }
    }
}

#[tokio::test]
async fn settle_short_circuits_on_identical_png_bytes_without_decoding_pixels() {
    // Valid 8-byte PNG signature + 25-byte IHDR chunk + truncated IDAT body:
    // `read_info()` succeeds, while full pixel decoding (`next_frame`) would fail.
    let valid_png = spec195::fake::picture_png(0, false);
    let mut header_only = valid_png[..33].to_vec();
    header_only.extend_from_slice(&[0, 0, 0, 4, b'I', b'D', b'A', b'T', 0xff, 0xff]);
    assert!(
        png::Decoder::new(header_only.as_slice())
            .read_info()
            .is_ok()
    );

    let root = tempfile::tempdir().unwrap();
    let store = WorkflowStore::new(root.path().join("workflows"));
    let doc = document("w", &[], &[("key", json!({"keys": "Tab"}), None)]);
    store
        .save(
            &domain::workflows::WorkflowName::parse("w").unwrap(),
            files(&doc, vec![]),
        )
        .unwrap();

    let session = HeaderOnlySession {
        screen: Arc::new(HeaderOnlyPngScreen {
            bytes: header_only,
            looks: std::sync::atomic::AtomicUsize::new(0),
        }),
        store,
        _root: root,
    };

    let out = Registry::builtin()
        .call(&session, "run_workflow", object(json!({"name": "w"})))
        .await
        .expect("ToolOutput");
    assert!(!out.is_error, "{out:?}");
    // 2 settle looks (byte-identical fast path, zero pixel decode) + 1 final screenshot.
    assert_eq!(
        session
            .screen
            .looks
            .load(std::sync::atomic::Ordering::SeqCst),
        3,
        "settle must wait for the second byte-identical look without eagerly decoding IDAT"
    );
}
