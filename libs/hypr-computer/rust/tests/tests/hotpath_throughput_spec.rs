//! Black-box specs for hot-path throughput upgrades:
//! - Concurrent CDP coordinate resolution for `controls` past the old 80-control cap
//!   (up to `limit`, deterministic order)
//! - Fast-path intermediate non-submitting `press_control` form fills in `batch`
//!   (preserving full settle/nav on final/submitting steps and all security/recording checks)
//! - Optional `screenshot` parameter on `launch_app` (default `false`)
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

use std::sync::{Arc, Mutex};

use ports::{
    Action, AppCommand, BoxFuture, Control, ControlTarget, Launched, Png, Point, PressedControl,
    Screen, ScreenError,
};
use serde_json::{Map, Value, json};
use spec26::web::Page;
use spec26::{Daemon, Env, Image, Shim};
use tools::{Admit, Call, CallError, Content, Outcome, Recording, Registry, ToolOutput};

const GREEN: [u8; 3] = [0x20, 0xb0, 0x40];
const YELLOW: [u8; 3] = [0xe0, 0xd0, 0x20];

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("JSON object")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PressCall {
    Full {
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    },
    Fast {
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    },
}

#[derive(Default)]
struct SpyState {
    presses: Vec<PressCall>,
    control_limits: Vec<usize>,
    screenshots: usize,
    launches: Vec<AppCommand>,
    launch_result: Option<Result<Launched, ScreenError>>,
}

struct SpyScreen {
    state: Mutex<SpyState>,
    controls: Vec<Control>,
}

impl SpyScreen {
    fn new(controls: Vec<Control>) -> Self {
        Self {
            state: Mutex::new(SpyState::default()),
            controls,
        }
    }

    fn with_launch(result: Result<Launched, ScreenError>) -> Self {
        let screen = Self::new(Vec::new());
        screen.state.lock().unwrap().launch_result = Some(result);
        screen
    }

    fn presses(&self) -> Vec<PressCall> {
        self.state.lock().unwrap().presses.clone()
    }

    fn control_limits(&self) -> Vec<usize> {
        self.state.lock().unwrap().control_limits.clone()
    }

    fn screenshots(&self) -> usize {
        self.state.lock().unwrap().screenshots
    }

    fn launches(&self) -> Vec<AppCommand> {
        self.state.lock().unwrap().launches.clone()
    }
}

impl Screen for SpyScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        self.state.lock().unwrap().screenshots += 1;
        Box::pin(async { Ok(Png(vec![0x89, b'P', b'N', b'G'])) })
    }

    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }

    fn launch(&self, app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        let mut state = self.state.lock().unwrap();
        state.launches.push(app);
        let result = state
            .launch_result
            .clone()
            .unwrap_or(Ok(Launched::Window { pid: 4242 }));
        Box::pin(async move { result })
    }

    fn controls(
        &self,
        _find: Option<String>,
        _role: Option<String>,
    ) -> BoxFuture<'_, Result<Option<Vec<Control>>, ScreenError>> {
        let list = self.controls.clone();
        Box::pin(async move { Ok(Some(list)) })
    }

    fn controls_limited(
        &self,
        find: Option<String>,
        role: Option<String>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Option<Vec<Control>>, ScreenError>> {
        self.state.lock().unwrap().control_limits.push(limit);
        self.controls(find, role)
    }

    fn press_control(
        &self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        self.state.lock().unwrap().presses.push(PressCall::Full {
            target,
            text,
            enter,
        });
        Box::pin(async {
            Ok(PressedControl {
                summary: "Pressed (full).".to_owned(),
                canonical_name: None,
            })
        })
    }

    fn press_control_fast(
        &self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        self.state.lock().unwrap().presses.push(PressCall::Fast {
            target,
            text,
            enter,
        });
        Box::pin(async {
            Ok(PressedControl {
                summary: "Filled (fast).".to_owned(),
                canonical_name: None,
            })
        })
    }
}

#[derive(Clone, Debug)]
struct LoggedCall {
    tool: String,
    arguments: Option<Map<String, Value>>,
    result: Outcome,
}

struct SpySession {
    screen: Arc<SpyScreen>,
    recording: Recording,
    logs: Mutex<Vec<LoggedCall>>,
}

impl SpySession {
    fn new(screen: Arc<SpyScreen>) -> Self {
        Self {
            screen,
            recording: Recording::new(),
            logs: Mutex::new(Vec::new()),
        }
    }

    async fn call(&self, tool: &str, args: Value) -> Result<ToolOutput, CallError> {
        Registry::builtin().call(self, tool, object(args)).await
    }

    fn logs(&self) -> Vec<LoggedCall> {
        self.logs.lock().unwrap().clone()
    }
}

impl Admit for SpySession {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        let screen = Arc::clone(&self.screen) as Arc<dyn Screen>;
        Box::pin(async move { Ok(screen) })
    }

    fn log(&self, call: &Call<'_>) {
        self.logs.lock().unwrap().push(LoggedCall {
            tool: call.tool.to_owned(),
            arguments: call.arguments.clone(),
            result: call.result,
        });
    }

    fn recording(&self) -> Option<&Recording> {
        Some(&self.recording)
    }
}

fn image_count(out: &ToolOutput) -> usize {
    out.content
        .iter()
        .filter(|c| matches!(c, Content::Image(_)))
        .count()
}

fn joined_text(out: &ToolOutput) -> String {
    out.content
        .iter()
        .filter_map(|c| match c {
            Content::Text(s) => Some(s.as_str()),
            Content::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn batch_routes_intermediate_text_fills_to_press_control_fast_and_keeps_full_settle_on_submit()
 {
    let screen = Arc::new(SpyScreen::new(Vec::new()));
    let session = SpySession::new(Arc::clone(&screen));

    // Intermediate non-submitting text fills use `press_control_fast`;
    // `enter: true`, clicks (`text: None`), and the final step use full `press_control`.
    let out = session
        .call(
            "batch",
            json!({
                "steps": [
                    {"action": "press_control", "id": 1, "text": "Ada Lovelace"},
                    {"action": "press_control", "id": 2, "text": "ada@example.com", "enter": false},
                    {"action": "press_control", "id": 3, "text": ""},
                    {"action": "press_control", "id": 4, "text": "search query", "enter": true},
                    {"action": "press_control", "name": "Submit"},
                    {"action": "press_control", "id": 5, "text": "trailing field"}
                ],
                "screenshot": false
            }),
        )
        .await
        .expect("batch call");
    assert!(!out.is_error, "{out:?}");

    assert_eq!(
        screen.presses(),
        vec![
            PressCall::Fast {
                target: ControlTarget::Id(1),
                text: Some("Ada Lovelace".to_owned()),
                enter: false,
            },
            PressCall::Fast {
                target: ControlTarget::Id(2),
                text: Some("ada@example.com".to_owned()),
                enter: false,
            },
            PressCall::Fast {
                target: ControlTarget::Id(3),
                text: Some(String::new()),
                enter: false,
            },
            PressCall::Full {
                target: ControlTarget::Id(4),
                text: Some("search query".to_owned()),
                enter: true,
            },
            PressCall::Full {
                target: ControlTarget::Name("Submit".to_owned()),
                text: None,
                enter: false,
            },
            PressCall::Full {
                target: ControlTarget::Id(5),
                text: Some("trailing field".to_owned()),
                enter: false,
            },
        ]
    );

    // Every fast step is still recorded and logged with redacted `text`.
    assert_eq!(session.recording.steps().len(), 6);
    let logged_presses: Vec<LoggedCall> = session
        .logs()
        .into_iter()
        .filter(|l| l.tool == "press_control")
        .collect();
    assert_eq!(logged_presses.len(), 6);
    assert!(
        logged_presses.iter().all(|l| l.result == Outcome::Ok),
        "all 6 press_control steps should log Ok: {logged_presses:?}"
    );
    assert_eq!(
        logged_presses[0]
            .arguments
            .as_ref()
            .and_then(|a| a.get("text")),
        Some(&json!({"characters": 12})),
        "fast press_control steps must still redact `text` in action logs"
    );
}

#[tokio::test]
async fn controls_passes_limit_hint_to_screen_and_formats_all_controls_up_to_limit() {
    let controls: Vec<Control> = (1..=260u32)
        .map(|id| Control {
            id,
            role: "push button".to_owned(),
            name: format!("Button {id}"),
            value: None,
            center: Some(Point {
                x: 20 + (id % 10) * 100,
                y: 20 + (id / 10) * 25,
            }),
            states: Vec::new(),
            secret: false,
        })
        .collect();
    let screen = Arc::new(SpyScreen::new(controls));
    let session = SpySession::new(Arc::clone(&screen));

    let default_out = session.call("controls", json!({})).await.expect("controls");
    assert!(!default_out.is_error, "{default_out:?}");
    let default_text = joined_text(&default_out);
    assert!(
        default_text.contains("Button 150") && default_text.contains("110 more controls"),
        "default limit is 150: {default_text}"
    );

    let full_out = session
        .call("controls", json!({"limit": 260}))
        .await
        .expect("controls limit 260");
    assert!(!full_out.is_error, "{full_out:?}");
    let full_text = joined_text(&full_out);
    assert!(
        full_text.contains("Button 260") && !full_text.contains("more controls"),
        "limit 260 shows all 260 controls: {full_text}"
    );
    assert_eq!(screen.control_limits(), vec![150, 260]);
}

#[tokio::test]
async fn launch_app_schema_and_optional_screenshot_behavior() {
    let spec = Registry::builtin()
        .list()
        .into_iter()
        .find(|t| t.name == "launch_app")
        .expect("launch_app exists");
    assert!(
        spec.description.to_lowercase().contains("screenshot"),
        "launch_app description must mention `screenshot`: {}",
        spec.description
    );
    let shot_prop = &spec.input_schema["properties"]["screenshot"];
    assert_eq!(shot_prop["type"], "boolean");
    assert_eq!(shot_prop["default"], json!(false));
    assert!(
        shot_prop["description"]
            .as_str()
            .is_some_and(|d| !d.trim().is_empty())
    );
    assert!(
        !spec.input_schema["required"]
            .as_array()
            .is_some_and(|r| r.contains(&json!("screenshot")))
    );

    // Default (absent), false, and null take no screenshot.
    let screen = Arc::new(SpyScreen::new(Vec::new()));
    let session = SpySession::new(Arc::clone(&screen));
    for args in [
        json!({"app": "foot"}),
        json!({"app": "foot", "screenshot": false}),
        json!({"app": "foot", "screenshot": null}),
    ] {
        let out = session.call("launch_app", args).await.expect("launch_app");
        assert!(!out.is_error, "{out:?}");
        assert_eq!(image_count(&out), 0, "{out:?}");
    }
    assert_eq!(screen.screenshots(), 0);

    // `screenshot: true` takes one screenshot after a successful launch.
    let out = session
        .call("launch_app", json!({"app": "foot", "screenshot": true}))
        .await
        .expect("launch_app screenshot true");
    assert!(!out.is_error, "{out:?}");
    assert_eq!(image_count(&out), 1, "{out:?}");
    assert_eq!(screen.screenshots(), 1);
    let recent_tools: Vec<String> = session
        .logs()
        .iter()
        .rev()
        .take(2)
        .map(|l| l.tool.clone())
        .collect();
    assert_eq!(recent_tools, vec!["screenshot", "launch_app"]);

    // Non-boolean `screenshot` is rejected before launching anything.
    let before_launches = screen.launches().len();
    let before_logs = session.logs().len();
    for bad in [json!("true"), json!(1), json!([true]), json!({})] {
        let err = session
            .call("launch_app", json!({"app": "foot", "screenshot": bad}))
            .await
            .expect_err("non-boolean screenshot must fail");
        assert!(
            matches!(err, CallError::InvalidArguments(ref msg) if msg.contains("screenshot")),
            "expected InvalidArguments naming screenshot, got {err:?}"
        );
    }
    assert_eq!(screen.launches().len(), before_launches);
    assert_eq!(screen.screenshots(), 1);
    let invalid_logs = &session.logs()[before_logs..];
    assert_eq!(invalid_logs.len(), 4);
    assert!(
        invalid_logs
            .iter()
            .all(|l| l.tool == "launch_app" && l.result == Outcome::Invalid),
        "invalid screenshot args must log Outcome::Invalid: {invalid_logs:?}"
    );

    // Failed launches never take a screenshot even when `screenshot: true`.
    for failure in [
        Ok(Launched::Exited {
            status: "exit status: 1".to_owned(),
            failed: true,
            output: "boom".to_owned(),
        }),
        Ok(Launched::PasswordManager),
        Err(ScreenError("no such binary".to_owned())),
    ] {
        let fail_screen = Arc::new(SpyScreen::with_launch(failure));
        let fail_session = SpySession::new(Arc::clone(&fail_screen));
        let out = fail_session
            .call("launch_app", json!({"app": "foot", "screenshot": true}))
            .await
            .expect("launch_app failure is tool error");
        assert!(out.is_error, "{out:?}");
        assert_eq!(image_count(&out), 0, "{out:?}");
        assert_eq!(fail_screen.screenshots(), 0);
    }
}

#[test]
fn controls_resolves_coordinates_past_80_on_dense_web_page() {
    let mut a = spec26::Agent::start();
    if !a.has_browser() {
        return;
    }
    let mut buttons = String::new();
    for i in 1..=120 {
        buttons.push_str(&format!(r#"<button id="b{i}">Btn {i:03}</button>"#));
    }
    let html = format!(
        r#"<!doctype html>
<html><head><title>Dense Controls</title><style>
  body {{ margin: 0; padding: 8px; background: #fff; }}
  .grid {{ display: grid; grid-template-columns: repeat(12, 95px); gap: 4px; }}
  button {{ height: 48px; font-size: 11px; padding: 2px; }}
</style></head>
<body><div class="grid">{buttons}</div></body></html>"#
    );
    a.web.page("/dense", Page::html(html));
    a.shim.open(&a.web.url("/dense"));

    // Default limit is 150, so all 120 buttons must appear in order and all 120
    // (well past the old 80-control cap) must have `@x,y` coordinates.
    let res = a.shim.call("controls", json!({}));
    assert!(!res.is_error(), "controls failed: {}", res.raw);
    let listed = res.text();
    let lines: Vec<&str> = listed.trim().lines().collect();
    assert_eq!(
        lines.len(),
        120,
        "expected 120 control lines, got {}:\n{listed}",
        lines.len()
    );
    for (idx, line) in lines.iter().enumerate() {
        let n = idx + 1;
        let expected_name = format!(r#""Btn {n:03}""#);
        assert!(
            line.contains(&expected_name),
            "control #{n} out of order: {line}"
        );
        assert!(
            line.contains(" @"),
            "control #{n} is missing @x,y coordinates (old 80-coord cap?): {line}"
        );
    }

    // Explicit smaller `limit` truncates cleanly with footer.
    let limited = a.shim.call("controls", json!({"limit": 50}));
    assert!(!limited.is_error(), "{}", limited.raw);
    let limited_text = limited.text();
    assert!(
        limited_text.contains("70 more controls"),
        "expected truncation footer: {limited_text}"
    );
    assert!(
        limited_text
            .trim()
            .lines()
            .take(50)
            .all(|line| line.contains(" @")),
        "first 50 controls should all have coords: {limited_text}"
    );
}

#[test]
fn batch_multi_field_web_form_fills_accurately_and_enforces_password_refusal() {
    let mut a = spec26::Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page(
        "/multi-form",
        Page::html(
            r#"<!doctype html>
<html><head><title>Multi-Field Form</title></head>
<body style="font-family:sans-serif;padding:16px;background:#fff;color:#111">
  <h1>Registration</h1>
  <p id="summary">Pending</p>
  <div>
    <label for="first">First Name</label>
    <input id="first" aria-label="First Name" type="text" value="OldFirst" />
    <label for="last">Last Name</label>
    <input id="last" aria-label="Last Name" type="text" value="OldLast" />
    <label for="email">Email</label>
    <input id="email" aria-label="Email" type="text" value="" />
    <label for="city">City</label>
    <input id="city" aria-label="City" type="text" value="" />
    <label for="plan">Plan</label>
    <select id="plan" aria-label="Plan">
      <option value="free">Free</option>
      <option value="pro">Pro</option>
      <option value="team">Team</option>
    </select>
    <label for="seats">Seats</label>
    <input id="seats" aria-label="Seats" type="range" min="1" max="100" value="5" />
    <label for="secret">Secret Password</label>
    <input id="secret" aria-label="Secret Password" type="password" value="" />
    <button id="submit" onclick="
      document.getElementById('summary').textContent =
        [
          document.getElementById('first').value,
          document.getElementById('last').value,
          document.getElementById('email').value,
          document.getElementById('city').value,
          document.getElementById('plan').value,
          document.getElementById('seats').value
        ].join('|');
    ">Submit Form</button>
  </div>
</body></html>"#,
        ),
    );
    a.shim.open(&a.web.url("/multi-form"));

    let listed = a.shim.call("controls", json!({}));
    assert!(!listed.is_error(), "{}", listed.raw);

    let find_id = |label: &str| -> u32 {
        listed
            .text()
            .lines()
            .find(|l| l.contains(&format!(r#""{label}""#)))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or_else(|| panic!("control {label:?} not found in:\n{}", listed.text()))
    };

    let first_id = find_id("First Name");
    let last_id = find_id("Last Name");
    let email_id = find_id("Email");
    let city_id = find_id("City");
    let plan_id = find_id("Plan");
    let seats_id = find_id("Seats");
    let secret_id = find_id("Secret Password");
    let submit_id = find_id("Submit Form");

    // Fill all 6 non-secret fields (fast intermediate steps) + click Submit (full settle) in one batch.
    let filled = a.shim.call(
        "batch",
        json!({
            "steps": [
                {"action": "press_control", "id": first_id, "text": "Ada"},
                {"action": "press_control", "id": last_id, "text": "Lovelace"},
                {"action": "press_control", "id": email_id, "text": "ada@example.com"},
                {"action": "press_control", "id": city_id, "text": "London"},
                {"action": "press_control", "id": plan_id, "text": "Team"},
                {"action": "press_control", "id": seats_id, "text": "42"},
                {"action": "press_control", "id": submit_id}
            ],
            "screenshot": true
        }),
    );
    assert!(!filled.is_error(), "batch form fill failed: {}", filled.raw);
    let shot = spec26::Image::from_result(&filled.raw["result"]);
    assert_eq!((shot.width, shot.height), (1280, 800));

    let screen_text = a.shim.call("read_screen", json!({}));
    assert!(!screen_text.is_error(), "{}", screen_text.raw);
    assert!(
        screen_text
            .text()
            .contains("Ada|Lovelace|ada@example.com|London|team|42"),
        "all 6 fields must be submitted accurately: {}",
        screen_text.text()
    );

    // Password refusal must still hold on intermediate fast-path press_control steps.
    let refused = a.shim.call(
        "batch",
        json!({
            "steps": [
                {"action": "press_control", "id": secret_id, "text": "hunter2"},
                {"action": "press_control", "id": city_id, "text": "ShouldNotRun"}
            ],
            "screenshot": false
        }),
    );
    assert!(
        refused.is_error(),
        "password fill in batch must be refused: {}",
        refused.raw
    );
}

#[test]
fn launch_app_with_screenshot_true_returns_window_png_and_false_omits_it() {
    let env = Env::new();
    let _daemon = Daemon::spawn(&env, env.command(&spec26::bin("hypr-computer-daemon")));
    let mut a = Shim::ready(&env);
    let app = env!("CARGO_BIN_EXE_hc-test-app");

    // Default (no screenshot) returns text only.
    let plain = a.call(
        "launch_app",
        json!({"app": app, "args": ["--top", "d02020", "--bottom", "2040d0"]}),
    );
    assert!(!plain.is_error(), "{}", plain.raw);
    assert!(
        plain.text().contains("window is on your screen"),
        "{}",
        plain.raw
    );
    let plain_blocks = plain.raw["result"]["content"].as_array().expect("content");
    assert_eq!(plain_blocks.len(), 1, "no image by default: {}", plain.raw);

    // `screenshot: true` returns text + 1280x800 PNG showing the launched window.
    let with_shot = a.call(
        "launch_app",
        json!({
            "app": app,
            "args": ["--top", "20b040", "--bottom", "e0d020"],
            "screenshot": true
        }),
    );
    assert!(!with_shot.is_error(), "{}", with_shot.raw);
    assert!(
        with_shot.text().contains("window is on your screen"),
        "{}",
        with_shot.raw
    );
    let blocks = with_shot.raw["result"]["content"]
        .as_array()
        .expect("content");
    assert_eq!(blocks.len(), 2, "text + image block: {}", with_shot.raw);
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["mimeType"], "image/png");
    let shot = Image::from_result(&with_shot.raw["result"]);
    assert_eq!((shot.width, shot.height), (1280, 800));
    assert_eq!(shot.pixel(640, 200), GREEN);
    assert_eq!(shot.pixel(640, 600), YELLOW);

    // Invalid non-boolean `screenshot` fails as protocol error naming `screenshot`.
    let bad = a.call("launch_app", json!({"app": app, "screenshot": "true"}));
    assert!(
        bad.raw.get("error").is_some(),
        "non-boolean screenshot must be invalid arguments: {}",
        bad.raw
    );
    assert!(
        bad.text().contains("screenshot"),
        "error should name screenshot: {}",
        bad.raw
    );

    // Failed launch with `screenshot: true` returns error text only, no image.
    let failed = a.call(
        "launch_app",
        json!({"app": "hc-no-such-app-hotpath", "screenshot": true}),
    );
    assert!(failed.is_error(), "{}", failed.raw);
    let fail_blocks = failed.raw["result"]["content"].as_array().expect("content");
    assert!(
        fail_blocks.iter().all(|b| b["type"] != "image"),
        "failed launch must not include screenshot: {}",
        failed.raw
    );
}
