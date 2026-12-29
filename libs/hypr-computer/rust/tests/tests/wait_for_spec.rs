//! Black-box tests for bounded event-driven `wait_for`:
//! - Tool registration (before `batch`), `readOnlyHint: true`, and schema validation
//! - Argument validation (requires at least one condition, valid `timeout_ms` range)
//! - `screen_change` detection and timeout behavior
//! - Optional `screenshot: true` attachment on both match and timeout
//! - Works under `--read-only` mode
//! - Immediate cancellation on `hypr-computer stop` (well under timeout) and recovery after `resume`
//! - Real browser (Chromium) `text`, `text_gone`, `control`, `control_gone`, `url_contains`,
//!   combined conditions, and password-field value redaction
#![forbid(unsafe_code)]

#[path = "../spec31/mod.rs"]
mod spec31;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use domain::limits::{Action as LimitAction, Refusal as LimitRefusal};
use ports::{
    Action as ScreenAction, AppCommand, BoxFuture, ControlTarget, Launched, Png, PressedControl,
    Screen, ScreenError, WaitCondition, WaitOutcome,
};
use serde_json::{Map, Value, json};
use spec31::{BLUE, GREEN, HEIGHT, Image, WIDTH, World};
use tools::{Admit, Call, CallError, Content, Outcome, Registry, ToolOutput};

/// Counts image content blocks in a raw JSON-RPC `tools/call` response.
fn image_count(raw: &Value) -> usize {
    raw["result"]["content"]
        .as_array()
        .map(|items| items.iter().filter(|b| b["type"] == "image").count())
        .unwrap_or(0)
}

/// Whether a Chromium-family browser is available on `PATH` or `HYPR_COMPUTER_BROWSER`.
fn has_browser() -> bool {
    if let Some(path) = std::env::var_os("HYPR_COMPUTER_BROWSER") {
        return Path::new(&path).is_file();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let names = [
        "chromium",
        "chromium-browser",
        "google-chrome-stable",
        "google-chrome",
    ];
    names.iter().any(|name| {
        std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(name))
            .any(|p| {
                p.metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
    })
}

/// Minimal local HTTP server serving one HTML body for any path.
struct HtmlServer {
    url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HtmlServer {
    fn start(html: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut line = String::new();
                        while reader.read_line(&mut line).unwrap_or(0) > 0 {
                            if line == "\r\n" || line == "\n" {
                                break;
                            }
                            line.clear();
                        }
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{html}",
                            html.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url: format!("http://{addr}/"),
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for HtmlServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn wait_for_is_listed_before_batch_as_read_only_with_expected_schema() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");
    let tools = agent.shim.tools();
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    let wait_pos = names
        .iter()
        .position(|&n| n == "wait_for")
        .unwrap_or_else(|| panic!("wait_for missing from tools/list: {names:?}"));
    let batch_pos = names
        .iter()
        .position(|&n| n == "batch")
        .unwrap_or_else(|| panic!("batch missing from tools/list: {names:?}"));
    assert!(
        wait_pos < batch_pos,
        "wait_for must be listed before batch: {names:?}"
    );

    let tool = &tools[wait_pos];
    assert_eq!(
        tool["annotations"]["readOnlyHint"],
        json!(true),
        "wait_for must declare readOnlyHint: true: {tool}"
    );
    let desc = tool["description"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    assert!(
        desc.contains("screenshot"),
        "wait_for description must mention screenshot: {desc}"
    );

    let props = &tool["inputSchema"]["properties"];
    for field in [
        "text",
        "text_gone",
        "control",
        "control_gone",
        "url_contains",
    ] {
        assert_eq!(
            props[field]["type"], "string",
            "{field} must be a string property: {props}"
        );
    }
    assert_eq!(props["screen_change"]["type"], "boolean", "{props}");
    assert_eq!(props["timeout_ms"]["type"], "integer", "{props}");
    assert_eq!(props["timeout_ms"]["minimum"], json!(500), "{props}");
    assert_eq!(props["timeout_ms"]["maximum"], json!(30000), "{props}");
    assert_eq!(props["timeout_ms"]["default"], json!(5000), "{props}");
    assert_eq!(props["screenshot"]["type"], "boolean", "{props}");
    assert_eq!(props["screenshot"]["default"], json!(false), "{props}");
    let batch_actions: Vec<&str> = tools[batch_pos]["inputSchema"]["properties"]["steps"]["items"]
        ["properties"]["action"]["enum"]
        .as_array()
        .unwrap_or_else(|| panic!("batch action enum missing: {}", tools[batch_pos]))
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        batch_actions.contains(&"wait_for"),
        "batch action enum must include wait_for: {batch_actions:?}"
    );
}

#[test]
fn wait_for_rejects_missing_conditions_and_invalid_arguments() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");

    for bad in [
        json!({}),
        json!({"timeout_ms": 1000}),
        json!({"screen_change": false}),
        json!({"text": ""}),
        json!({"text": "   "}),
        json!({"text": 42}),
        json!({"text_gone": ""}),
        json!({"control": ""}),
        json!({"control_gone": ""}),
        json!({"url_contains": ""}),
        json!({"screen_change": "yes"}),
        json!({"text": "Done", "timeout_ms": 499}),
        json!({"text": "Done", "timeout_ms": 30001}),
        json!({"text": "Done", "screenshot": "true"}),
    ] {
        let reply = agent.shim.call("wait_for", bad.clone());
        assert_eq!(
            reply.raw["error"]["code"],
            json!(-32602),
            "expected invalid-arguments error for {bad}: {}",
            reply.raw
        );
    }
}

#[test]
fn wait_for_screen_change_detects_new_frame_and_times_out_when_idle() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");
    let _notes = agent.launch(&world.env, "notes", (GREEN, BLUE));

    // Idle screen: screen_change must time out cleanly (not isError).
    let start = Instant::now();
    let timed_out = agent.shim.ok(
        "wait_for",
        json!({"screen_change": true, "timeout_ms": 600}),
    );
    let elapsed = start.elapsed();
    assert!(
        timed_out.text().contains("Timed out") && timed_out.text().contains("screen_change"),
        "expected timeout summary: {}",
        timed_out.raw
    );
    assert!(
        elapsed >= Duration::from_millis(450),
        "screen_change timed out too early ({elapsed:?}): {}",
        timed_out.raw
    );

    // Spawn a second test app directly on the agent's screen socket after 250ms
    // so a new Wayland commit arrives while wait_for is actively waiting.
    let socket = world.env.screen_socket(agent.session);
    let app_bin = world.env.app_program("flash");
    let log_path = world.env.path("flash.log");
    let mut helper = world.env.command(Path::new("/bin/sh"));
    helper
        .args([
            "-c",
            "sleep 0.25; exec \"$1\" --top ff8000 --bottom 800080 --log \"$2\"",
            "sh",
        ])
        .arg(&app_bin)
        .arg(&log_path)
        .env("WAYLAND_DISPLAY", &socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = helper.spawn().unwrap();

    let wait_start = Instant::now();
    let matched = agent.shim.ok(
        "wait_for",
        json!({"screen_change": true, "timeout_ms": 5000}),
    );
    let wait_elapsed = wait_start.elapsed();
    let _ = child.kill();
    let _ = child.wait();

    assert!(
        matched.text().contains("Matched") && matched.text().contains("screen_change"),
        "expected screen_change match: {}",
        matched.raw
    );
    assert!(
        wait_elapsed < Duration::from_millis(3500),
        "screen_change took too long ({wait_elapsed:?}): {}",
        matched.raw
    );
}

#[test]
fn wait_for_screenshot_option_attaches_image_on_match_and_timeout_and_works_read_only() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");
    let _notes = agent.launch(&world.env, "notes", (GREEN, BLUE));

    world.user_runs(&["allow", "--read-only"]);

    // Default screenshot: false -> no image block.
    let no_shot = agent.shim.ok(
        "wait_for",
        json!({"text_gone": "__absent__", "timeout_ms": 500}),
    );
    assert!(
        no_shot.text().contains("Matched"),
        "expected immediate match: {}",
        no_shot.raw
    );
    assert_eq!(image_count(&no_shot.raw), 0, "{}", no_shot.raw);

    // screenshot: true on match -> attaches 1280x800 PNG.
    let match_shot = agent.shim.ok(
        "wait_for",
        json!({"text_gone": "__absent__", "timeout_ms": 500, "screenshot": true}),
    );
    assert!(match_shot.text().contains("Matched"), "{}", match_shot.raw);
    assert_eq!(image_count(&match_shot.raw), 1, "{}", match_shot.raw);
    let img = Image::from_result(&match_shot.raw["result"]);
    assert_eq!((img.width, img.height), (WIDTH, HEIGHT));

    // screenshot: true on timeout -> still attaches 1280x800 PNG.
    let timeout_shot = agent.shim.ok(
        "wait_for",
        json!({"screen_change": true, "timeout_ms": 500, "screenshot": true}),
    );
    assert!(
        timeout_shot.text().contains("Timed out"),
        "{}",
        timeout_shot.raw
    );
    assert_eq!(image_count(&timeout_shot.raw), 1, "{}", timeout_shot.raw);
    let img2 = Image::from_result(&timeout_shot.raw["result"]);
    assert_eq!((img2.width, img2.height), (WIDTH, HEIGHT));

    world.user_runs(&["allow", "--off"]);
}

#[test]
fn wait_for_cancels_immediately_on_hypr_computer_stop() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");
    let _notes = agent.launch(&world.env, "notes", (GREEN, BLUE));

    let id = agent.shim.begin(
        "wait_for",
        json!({"screen_change": true, "timeout_ms": 15000}),
    );
    thread::sleep(Duration::from_millis(150));

    let stop_started = Instant::now();
    world.user_runs(&["stop"]);
    let reply = agent.shim.finish(id, Duration::from_secs(5));
    let elapsed = stop_started.elapsed();

    assert!(
        reply.raw.get("error").is_none()
            && reply.raw["result"]["isError"] == json!(true)
            && reply.text().contains("Stopped by the user"),
        "expected stopped tool error, got: {}",
        reply.raw
    );
    assert!(
        elapsed < Duration::from_millis(1500),
        "wait_for took {elapsed:?} to abort after `hypr-computer stop` (expected immediate)"
    );

    world.user_runs(&["resume"]);
    let resumed = agent.shim.ok(
        "wait_for",
        json!({"text_gone": "__absent__", "timeout_ms": 500}),
    );
    assert!(resumed.text().contains("Matched"), "{}", resumed.raw);
}

#[test]
fn wait_for_browser_conditions_and_password_redaction() {
    if !has_browser() {
        return;
    }

    const HTML: &str = r#"<!doctype html>
<html><head><title>Wait For Test</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>Async Panel</h1>
  <p id="status">Loading data...</p>
  <label for="pw">Secret Code</label>
  <input id="pw" aria-label="Secret Code" type="password" value="s3cr3t-pw-999" />
  <div id="actions">
    <button id="busy">Busy</button>
    <button id="go">Start Async</button>
  </div>
  <script>
    document.getElementById('go').addEventListener('click', () => {
      setTimeout(() => {
        document.getElementById('status').textContent = 'Async Ready!';
        const busy = document.getElementById('busy');
        if (busy) busy.remove();
        const next = document.createElement('button');
        next.id = 'continue';
        next.textContent = 'Continue';
        document.getElementById('actions').appendChild(next);
        history.pushState({}, '', '/async-done');
      }, 350);
    });
  </script>
</body></html>"#;

    let server = HtmlServer::start(HTML);
    let mut world = World::new();
    let mut agent = world.agent("alpha");

    agent
        .shim
        .ok("open_url", json!({"url": server.url, "screenshot": false}));

    // Security: password input values must NEVER be matched by `text` or `control`.
    let pw_text = agent.shim.ok(
        "wait_for",
        json!({"text": "s3cr3t-pw-999", "timeout_ms": 600}),
    );
    assert!(
        pw_text.text().contains("Timed out"),
        "wait_for(text) must never match password field values: {}",
        pw_text.raw
    );
    let pw_ctrl = agent.shim.ok(
        "wait_for",
        json!({"control": "s3cr3t-pw-999", "timeout_ms": 600}),
    );
    assert!(
        pw_ctrl.text().contains("Timed out"),
        "wait_for(control) must never match password field values: {}",
        pw_ctrl.raw
    );

    // Trigger async SPA transition (fires 350ms after click).
    agent
        .shim
        .ok("press_control", json!({"name": "Start Async"}));

    // Wait for all five browser conditions simultaneously + screenshot.
    let started = Instant::now();
    let combined = agent.shim.ok(
        "wait_for",
        json!({
            "text": "Async Ready!",
            "text_gone": "Loading data...",
            "control": "Continue",
            "control_gone": "Busy",
            "url_contains": "/async-done",
            "timeout_ms": 5000,
            "screenshot": true
        }),
    );
    let took = started.elapsed();

    let summary = combined.text();
    assert!(
        summary.contains("Matched") && !summary.contains("Timed out"),
        "expected combined wait_for match: {}",
        combined.raw
    );
    assert!(
        summary.contains("/async-done"),
        "expected matched URL detail: {summary}"
    );
    assert!(
        took < Duration::from_millis(4000),
        "combined browser wait took too long ({took:?}): {summary}"
    );
    assert_eq!(image_count(&combined.raw), 1, "{}", combined.raw);
    let shot = Image::from_result(&combined.raw["result"]);
    assert_eq!((shot.width, shot.height), (WIDTH, HEIGHT));

    // Already-satisfied condition returns immediately.
    let instant_start = Instant::now();
    let instant = agent.shim.ok(
        "wait_for",
        json!({"text": "Async Ready!", "timeout_ms": 5000}),
    );
    assert!(
        instant.text().contains("Matched") && instant_start.elapsed() < Duration::from_secs(2),
        "already-satisfied condition should return immediately: {}",
        instant.raw
    );

    // Unmatched url_contains times out cleanly.
    let miss_url = agent.shim.ok(
        "wait_for",
        json!({"url_contains": "/never-exists", "timeout_ms": 600}),
    );
    assert!(
        miss_url.text().contains("Timed out") && miss_url.text().contains("/never-exists"),
        "expected url_contains timeout: {}",
        miss_url.raw
    );
}

fn json_obj(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("JSON object")
}

fn output_text(out: &ToolOutput) -> String {
    out.content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.as_str()),
            Content::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn output_images(out: &ToolOutput) -> usize {
    out.content
        .iter()
        .filter(|c| matches!(c, Content::Image(_)))
        .count()
}

struct MockBatchScreen {
    events: Arc<Mutex<Vec<String>>>,
    seen_wait: Arc<Mutex<Option<WaitCondition>>>,
    wait_outcome: WaitOutcome,
    stop_on_wait: bool,
    stopped_this_call: AtomicBool,
}

impl Screen for MockBatchScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async move {
            self.events.lock().unwrap().push("screenshot".to_owned());
            Ok(Png(vec![137, 80, 78, 71]))
        })
    }

    fn act(&self, _action: ScreenAction) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }

    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Err(ScreenError("mock screen cannot launch".to_owned())) })
    }

    fn press_control(
        &self,
        target: ControlTarget,
        _text: Option<String>,
        _enter: bool,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        Box::pin(async move {
            let label = match target {
                ControlTarget::Id(id) => format!("#{id}"),
                ControlTarget::Name(name) => name,
            };
            self.events
                .lock()
                .unwrap()
                .push(format!("press_control:{label}"));
            Ok(PressedControl {
                summary: format!("Pressed {label}."),
                canonical_name: None,
            })
        })
    }

    fn wait_for(
        &self,
        condition: WaitCondition,
    ) -> BoxFuture<'_, Result<WaitOutcome, ScreenError>> {
        Box::pin(async move {
            self.events.lock().unwrap().push("wait_for".to_owned());
            *self.seen_wait.lock().unwrap() = Some(condition);
            if self.stop_on_wait {
                self.stopped_this_call.store(true, Ordering::SeqCst);
                return Err(ScreenError("the call was stopped".to_owned()));
            }
            Ok(self.wait_outcome.clone())
        })
    }

    fn end_call(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            if self.stopped_this_call.swap(false, Ordering::SeqCst) {
                Some("Stopped by the user.".to_owned())
            } else {
                None
            }
        })
    }
}

struct MockBatchSession {
    events: Arc<Mutex<Vec<String>>>,
    seen_wait: Arc<Mutex<Option<WaitCondition>>>,
    checked_effects: Mutex<Vec<&'static str>>,
    logged: Mutex<Vec<(String, Outcome)>>,
    wait_outcome: WaitOutcome,
    stop_on_wait: bool,
}

impl MockBatchSession {
    fn new(wait_outcome: WaitOutcome, stop_on_wait: bool) -> Self {
        Self {
            events: Arc::new(Mutex::new(Vec::new())),
            seen_wait: Arc::new(Mutex::new(None)),
            checked_effects: Mutex::new(Vec::new()),
            logged: Mutex::new(Vec::new()),
            wait_outcome,
            stop_on_wait,
        }
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    fn effects(&self) -> Vec<&'static str> {
        self.checked_effects.lock().unwrap().clone()
    }

    fn logged(&self) -> Vec<(String, Outcome)> {
        self.logged.lock().unwrap().clone()
    }
}

impl Admit for MockBatchSession {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        let screen = Arc::new(MockBatchScreen {
            events: self.events.clone(),
            seen_wait: self.seen_wait.clone(),
            wait_outcome: self.wait_outcome.clone(),
            stop_on_wait: self.stop_on_wait,
            stopped_this_call: AtomicBool::new(false),
        });
        Box::pin(async move { Ok(screen as Arc<dyn Screen>) })
    }

    fn allows(&self, action: LimitAction<'_>) -> Result<(), LimitRefusal> {
        let kind = match action {
            LimitAction::Look => "look",
            LimitAction::Input { .. } => "input",
            LimitAction::Launch { .. } => "launch",
            LimitAction::Open { .. } => "open",
        };
        self.checked_effects.lock().unwrap().push(kind);
        Ok(())
    }

    fn log(&self, call: &Call<'_>) {
        self.logged
            .lock()
            .unwrap()
            .push((call.tool.to_owned(), call.result));
    }
}

#[tokio::test]
async fn batch_wait_for_mock_registry_runs_validates_times_out_and_stops() {
    let reg = Registry::builtin();

    // 1. Happy path: press_control -> wait_for -> press_control + 1 final screenshot (no intermediate screenshot).
    let session = MockBatchSession::new(
        WaitOutcome {
            matched: true,
            elapsed_ms: 18,
            detail: "text \"Saved\"".to_owned(),
        },
        false,
    );
    let out = reg
        .call(
            &session,
            "batch",
            json_obj(json!({
                "steps": [
                    {"action": "press_control", "name": "Save"},
                    {"action": "wait_for", "text": "Saved", "timeout_ms": 2000},
                    {"action": "press_control", "name": "Continue"},
                ],
                "screenshot": true,
            })),
        )
        .await
        .expect("batch should succeed");
    assert!(!out.is_error, "{out:?}");
    let text = output_text(&out);
    assert!(
        text.contains("Step 1 (press_control): Pressed Save.")
            && text.contains("Step 2 (wait_for): Matched text \"Saved\" after 18ms.")
            && text.contains("Step 3 (press_control): Pressed Continue."),
        "unexpected batch summary: {text}"
    );
    assert_eq!(output_images(&out), 1, "expected 1 final screenshot only");
    assert_eq!(
        session.events(),
        [
            "press_control:Save",
            "wait_for",
            "press_control:Continue",
            "screenshot"
        ],
        "wait_for inside batch must not take an intermediate screenshot"
    );
    assert_eq!(
        session.seen_wait.lock().unwrap().clone(),
        Some(WaitCondition {
            text: Some("Saved".to_owned()),
            timeout_ms: 2000,
            ..WaitCondition::default()
        })
    );
    // Batch (input) -> press_control (input) -> wait_for (look) -> press_control (input) -> screenshot (look).
    assert_eq!(
        session.effects(),
        ["input", "input", "look", "input", "look"]
    );

    // 2. Invalid wait_for steps are rejected up-front BEFORE step 1 runs.
    let invalid_session = MockBatchSession::new(
        WaitOutcome {
            matched: true,
            elapsed_ms: 1,
            detail: String::new(),
        },
        false,
    );
    for bad_step in [
        json!({"action": "wait_for"}),
        json!({"action": "wait_for", "text": "   "}),
        json!({"action": "wait_for", "text": "Saved", "timeout_ms": 499}),
        json!({"action": "wait_for", "text": "Saved", "timeout_ms": 30001}),
        json!({"action": "wait_for", "text": "Saved", "screenshot": true}),
    ] {
        let err = reg
            .call(
                &invalid_session,
                "batch",
                json_obj(json!({
                    "steps": [
                        {"action": "press_control", "name": "Save"},
                        bad_step,
                    ],
                    "screenshot": false,
                })),
            )
            .await
            .expect_err("invalid wait_for step must be rejected up-front");
        assert!(
            matches!(err, CallError::InvalidArguments(ref msg) if msg.contains("step 2")),
            "expected InvalidArguments naming step 2, got {err:?}"
        );
    }
    assert!(
        invalid_session.events().is_empty(),
        "no step may execute when a wait_for step is invalid: {:?}",
        invalid_session.events()
    );

    // 3. Timeout on wait_for inside batch stops subsequent steps and returns an error.
    let timeout_session = MockBatchSession::new(
        WaitOutcome {
            matched: false,
            elapsed_ms: 600,
            detail: "text \"Never\"".to_owned(),
        },
        false,
    );
    let timed_out = reg
        .call(
            &timeout_session,
            "batch",
            json_obj(json!({
                "steps": [
                    {"action": "press_control", "name": "Save"},
                    {"action": "wait_for", "text": "Never", "timeout_ms": 600},
                    {"action": "press_control", "name": "Continue"},
                ],
                "screenshot": true,
            })),
        )
        .await
        .expect("timed-out batch returns ToolOutput::error");
    assert!(timed_out.is_error, "{timed_out:?}");
    let text = output_text(&timed_out);
    assert!(
        text.contains("Step 2 (wait_for): Timed out after 600ms waiting for text \"Never\".")
            && text.contains("The 1 step after step 2 wasn't run."),
        "unexpected timeout batch text: {text}"
    );
    assert_eq!(output_images(&timed_out), 0);
    assert_eq!(timeout_session.events(), ["press_control:Save", "wait_for"]);

    // 4. User stop during wait_for inside batch aborts immediately and logs Outcome::Stopped.
    let stop_session = MockBatchSession::new(
        WaitOutcome {
            matched: true,
            elapsed_ms: 1,
            detail: String::new(),
        },
        true,
    );
    let stopped = reg
        .call(
            &stop_session,
            "batch",
            json_obj(json!({
                "steps": [
                    {"action": "press_control", "name": "Save"},
                    {"action": "wait_for", "text": "Saved", "timeout_ms": 5000},
                    {"action": "press_control", "name": "Continue"},
                ],
                "screenshot": false,
            })),
        )
        .await
        .expect("stopped batch returns ToolOutput::error");
    assert!(stopped.is_error, "{stopped:?}");
    let text = output_text(&stopped);
    assert!(
        text.contains("Step 2 (wait_for): Stopped by the user.")
            && text.contains("The 1 step after step 2 wasn't run."),
        "unexpected stopped batch text: {text}"
    );
    assert_eq!(stop_session.events(), ["press_control:Save", "wait_for"]);
    assert_eq!(
        stop_session.logged().last(),
        Some(&("batch".to_owned(), Outcome::Stopped))
    );
}

#[test]
fn wait_for_inside_batch_runs_end_to_end_in_browser() {
    if !has_browser() {
        return;
    }

    const HTML: &str = r#"<!doctype html>
<html><head><title>Batch Wait For Test</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>Batch Async Panel</h1>
  <p id="status">Idle</p>
  <div id="actions">
    <button id="go">Start Async</button>
    <button id="reset">Reset</button>
  </div>
  <script>
    document.getElementById('go').addEventListener('click', () => {
      document.getElementById('status').textContent = 'Working...';
      setTimeout(() => {
        document.getElementById('status').textContent = 'Async Ready!';
        if (!document.getElementById('continue')) {
          const next = document.createElement('button');
          next.id = 'continue';
          next.textContent = 'Continue';
          next.addEventListener('click', () => {
            document.getElementById('status').textContent = 'Workflow Complete!';
          });
          document.getElementById('actions').appendChild(next);
        }
      }, 300);
    });
    document.getElementById('reset').addEventListener('click', () => {
      document.getElementById('status').textContent = 'Reset Done';
    });
  </script>
</body></html>"#;

    let server = HtmlServer::start(HTML);
    let mut world = World::new();
    let mut agent = world.agent("alpha");

    agent
        .shim
        .ok("open_url", json!({"url": server.url, "screenshot": false}));

    // Invalid wait_for steps inside batch must be rejected up-front before Start Async runs.
    for bad_step in [
        json!({"action": "wait_for"}),
        json!({"action": "wait_for", "text": "Async Ready!", "timeout_ms": 100}),
        json!({"action": "wait_for", "text": "Async Ready!", "screenshot": true}),
    ] {
        let reply = agent.shim.call(
            "batch",
            json!({
                "steps": [
                    {"action": "press_control", "name": "Start Async"},
                    bad_step,
                ],
                "screenshot": false,
            }),
        );
        assert_eq!(
            reply.raw["error"]["code"],
            json!(-32602),
            "invalid wait_for step inside batch must return -32602: {}",
            reply.raw
        );
    }
    let screen_before = agent.shim.ok("read_screen", json!({}));
    assert!(
        screen_before.text().contains("Idle") && !screen_before.text().contains("Working"),
        "invalid batch must not have clicked Start Async: {}",
        screen_before.raw
    );

    // Full multi-stage flow in ONE batch call: click -> wait_for -> follow-up click + final screenshot.
    let started = Instant::now();
    let reply = agent.shim.ok(
        "batch",
        json!({
            "steps": [
                {"action": "press_control", "name": "Start Async"},
                {"action": "wait_for", "text": "Async Ready!", "control": "Continue", "timeout_ms": 5000},
                {"action": "press_control", "name": "Continue"},
            ],
            "screenshot": true,
        }),
    );
    let elapsed = started.elapsed();
    let summary = reply.text();
    assert!(
        summary.contains("Step 1 (press_control):")
            && summary.contains("Step 2 (wait_for): Matched")
            && summary.contains("Step 3 (press_control):"),
        "expected all 3 batch steps to succeed: {}",
        reply.raw
    );
    assert!(
        elapsed < Duration::from_millis(4500),
        "batched wait_for flow took too long ({elapsed:?}): {summary}"
    );
    assert_eq!(
        image_count(&reply.raw),
        1,
        "expected exactly 1 final screenshot from batch: {}",
        reply.raw
    );
    let shot = Image::from_result(&reply.raw["result"]);
    assert_eq!((shot.width, shot.height), (WIDTH, HEIGHT));

    let screen_after = agent.shim.ok("read_screen", json!({}));
    assert!(
        screen_after.text().contains("Workflow Complete!"),
        "expected step 3 to complete workflow after wait_for matched: {}",
        screen_after.raw
    );

    // Timed-out wait_for inside batch stops subsequent steps and returns isError: true with 0 images.
    let timed_out = agent.shim.call(
        "batch",
        json!({
            "steps": [
                {"action": "press_control", "name": "Reset"},
                {"action": "wait_for", "text": "Never Appears", "timeout_ms": 600},
                {"action": "press_control", "name": "Start Async"},
            ],
            "screenshot": true,
        }),
    );
    assert!(
        timed_out.raw.get("error").is_none() && timed_out.raw["result"]["isError"] == json!(true),
        "expected isError: true when wait_for times out inside batch: {}",
        timed_out.raw
    );
    let timeout_text = timed_out.text();
    assert!(
        timeout_text.contains("Step 2 (wait_for): Timed out")
            && timeout_text.contains("The 1 step after step 2 wasn't run."),
        "expected timeout summary stopping step 3: {}",
        timed_out.raw
    );
    assert_eq!(image_count(&timed_out.raw), 0, "{}", timed_out.raw);
    let after_timeout = agent.shim.ok("read_screen", json!({}));
    assert!(
        after_timeout.text().contains("Reset Done") && !after_timeout.text().contains("Working"),
        "step 3 must not have run after step 2 wait_for timed out: {}",
        after_timeout.raw
    );
}
