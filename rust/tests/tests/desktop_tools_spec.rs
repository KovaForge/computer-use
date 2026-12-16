//! FORK PATCH: #2: the tools for the user's real desktop (`desktop_screenshot`,
//! `desktop_windows`, `desktop_input`), driven through `tools::Registry` with a fake session and a
//! fake desktop, and the Hyprland adapter against a fake IPC socket. No test here touches the
//! desktop of the machine running it.
#![forbid(unsafe_code)]

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::SystemTime;

use domain::desktop::{Combo, Monitor, Rect, Shortcut, Window};
use domain::limits::{Action, Allow, Limits, Refusal as LimitRefusal};
use ports::{
    AppCommand, BoxFuture, DesktopError, DesktopInput, Launched, Png, Screen, ScreenError,
    UserDesktop,
};
use serde_json::{Map, Value, json};
use tools::{Admit, Call, CallError, Content, Registry, ToolOutput};

const TERMINAL: &str = "0xaaa1";
const SECRETS: &str = "0xbbb2";
const ELSEWHERE: &str = "0xccc3";

fn window(address: &str, class: &str, x: i32, width: i32, workspace: &str) -> Window {
    Window {
        address: address.to_owned(),
        class: class.to_owned(),
        initial_class: class.to_owned(),
        title: format!("title of {class}"),
        workspace: workspace.to_owned(),
        rect: Rect {
            x,
            y: 26,
            width,
            height: 800,
        },
        mapped: true,
        ..Window::default()
    }
}

#[derive(Debug, Default)]
struct State {
    windows: Vec<Window>,
    active: Option<String>,
    pointer: (i32, i32),
    locked: bool,
    /// Focusing does nothing, as when something else holds focus.
    focus_fails: bool,
    /// The window that takes focus when the pointer moves.
    under_pointer: Option<String>,
    /// The window that takes focus after the first input.
    steals_after_input: Option<String>,
    /// What was done to the desktop, in order.
    done: Vec<String>,
    captured: Vec<(Rect, f64)>,
}

#[derive(Debug, Default)]
struct FakeDesktop(Mutex<State>);

impl FakeDesktop {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }
}

fn ready<'a, T: Send + 'a>(value: T) -> BoxFuture<'a, Result<T, DesktopError>> {
    Box::pin(async move { Ok(value) })
}

impl UserDesktop for FakeDesktop {
    fn windows(&self) -> BoxFuture<'_, Result<Vec<Window>, DesktopError>> {
        ready(self.state().windows.clone())
    }
    fn monitors(&self) -> BoxFuture<'_, Result<Vec<Monitor>, DesktopError>> {
        ready(vec![Monitor {
            name: "eDP-1".to_owned(),
            rect: Rect {
                x: 0,
                y: 0,
                width: 3072,
                height: 1728,
            },
            scale: 1.25,
            focused: true,
            workspace: "1".to_owned(),
            special: String::new(),
        }])
    }
    fn active_window(&self) -> BoxFuture<'_, Result<Option<String>, DesktopError>> {
        ready(self.state().active.clone())
    }
    fn locked(&self) -> BoxFuture<'_, Result<bool, DesktopError>> {
        ready(self.state().locked)
    }
    fn shortcuts(&self) -> BoxFuture<'_, Result<Vec<Shortcut>, DesktopError>> {
        ready(vec![Shortcut {
            modmask: 8,
            key: "TAB".to_owned(),
        }])
    }
    fn focus(&self, address: String) -> BoxFuture<'_, Result<(), DesktopError>> {
        let mut state = self.state();
        state.done.push(format!("focus {address}"));
        if !state.focus_fails {
            state.active = Some(address);
        }
        ready(())
    }
    fn move_pointer(&self, x: i32, y: i32) -> BoxFuture<'_, Result<(), DesktopError>> {
        let mut state = self.state();
        state.done.push(format!("move {x} {y}"));
        state.pointer = (x, y);
        if let Some(other) = state.under_pointer.clone() {
            state.active = Some(other);
        }
        ready(())
    }
    fn pointer(&self) -> BoxFuture<'_, Result<(i32, i32), DesktopError>> {
        ready(self.state().pointer)
    }
    fn capture(&self, region: Rect, scale: f64) -> BoxFuture<'_, Result<Png, DesktopError>> {
        self.state().captured.push((region, scale));
        // Only the header is read: signature, IHDR's length and name, width, height.
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        for side in [region.width, region.height] {
            png.extend(((f64::from(side) * scale).round() as u32).to_be_bytes());
        }
        ready(Png(png))
    }
    fn input(&self, input: DesktopInput) -> BoxFuture<'_, Result<(), DesktopError>> {
        let mut state = self.state();
        state.done.push(match input {
            DesktopInput::Click { button, count } => format!("click {} {count}", button.name()),
            DesktopInput::Scroll { down, right } => format!("scroll {down} {right}"),
            DesktopInput::Type(text) => format!("type {text}"),
            DesktopInput::Key(Combo { modifiers, key }) => {
                format!("key {} {key}", modifiers.join("+"))
            }
        });
        if let Some(other) = state.steals_after_input.clone() {
            state.active = Some(other);
        }
        ready(())
    }
}

/// The agent's screen, of which these tools use only the stop switch.
struct AgentScreen {
    stopped: bool,
}

impl Screen for AgentScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async { Err(ScreenError("the agent screen wasn't asked for".into())) })
    }
    fn act(&self, _action: ports::Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Err(ScreenError("the agent screen gets no input".into())) })
    }
    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Err(ScreenError("nothing is started".into())) })
    }
    fn allow_input(&self) -> BoxFuture<'_, bool> {
        let allowed = !self.stopped;
        Box::pin(async move { allowed })
    }
}

struct Session {
    desktop: Arc<FakeDesktop>,
    on: bool,
    stopped: bool,
    limits: Limits,
    logged: Mutex<Vec<Map<String, Value>>>,
}

impl Admit for Session {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        let screen = AgentScreen {
            stopped: self.stopped,
        };
        Box::pin(async move { Ok(Arc::new(screen) as Arc<dyn Screen>) })
    }
    fn allows(&self, action: Action<'_>) -> Result<(), LimitRefusal> {
        self.limits.check(action, SystemTime::now())
    }
    fn log(&self, call: &Call<'_>) {
        self.logged.lock().unwrap().extend(call.arguments.clone());
    }
    fn user_desktop(&self) -> Option<&dyn UserDesktop> {
        Some(self.desktop.as_ref())
    }
    fn desktop_input(&self) -> bool {
        self.on
    }
}

/// A terminal and a password manager in view, a browser on a workspace that isn't.
fn session() -> Session {
    let desktop = FakeDesktop::default();
    desktop.state().windows = vec![
        window(TERMINAL, "foot", 200, 1000, "1"),
        window(SECRETS, "org.keepassxc.KeePassXC", 1300, 600, "1"),
        window(ELSEWHERE, "chromium", 200, 1000, "4"),
    ];
    Session {
        desktop: Arc::new(desktop),
        on: true,
        stopped: false,
        limits: Limits::none(),
        logged: Mutex::default(),
    }
}

fn limited(allow: Allow) -> Session {
    Session {
        limits: Limits::set(&allow, SystemTime::now()),
        ..session()
    }
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap()
}

async fn call(s: &Session, tool: &str, arguments: Value) -> ToolOutput {
    Registry::builtin()
        .call(s, tool, args(arguments))
        .await
        .expect("a result")
}

async fn input(s: &Session, mut arguments: Value) -> ToolOutput {
    if arguments.get("address").is_none() {
        arguments["address"] = json!(TERMINAL);
    }
    call(s, "desktop_input", arguments).await
}

fn said(out: &ToolOutput) -> String {
    out.content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.as_str()),
            Content::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[track_caller]
fn refused(out: &ToolOutput, why: &str) {
    assert!(out.is_error && said(out).contains(why), "{}", said(out));
}

fn done(s: &Session) -> Vec<String> {
    s.desktop.state().done.clone()
}

/// What reached the windows: everything but focus and pointer moves.
fn sent(s: &Session) -> Vec<String> {
    done(s)
        .into_iter()
        .filter(|d| !d.starts_with("focus") && !d.starts_with("move"))
        .collect()
}

#[tokio::test]
async fn input_is_refused_unless_the_user_turned_it_on() {
    let s = Session {
        on: false,
        ..session()
    };
    for arguments in [
        json!({"action": "click", "x": 1, "y": 1}),
        json!({"action": "type", "text": "hi"}),
        json!({"nonsense": true}),
    ] {
        let out = input(&s, arguments).await;
        refused(&out, "desktop_input is turned off");
        assert!(said(&out).contains("desktop_input = true"));
    }
    assert!(done(&s).is_empty());
}

/// A session that says nothing about the desktop has no input and no desktop.
#[tokio::test]
async fn a_session_is_off_by_default() {
    struct Plain;
    impl Admit for Plain {
        fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
            Box::pin(async { Ok(Arc::new(AgentScreen { stopped: false }) as Arc<dyn Screen>) })
        }
    }
    let registry = Registry::builtin();
    let arguments = args(json!({"action": "type", "address": TERMINAL, "text": "hi"}));
    let out = registry
        .call(&Plain, "desktop_input", arguments)
        .await
        .unwrap();
    refused(&out, "desktop_input is turned off");
    for tool in ["desktop_windows", "desktop_screenshot"] {
        let out = registry.call(&Plain, tool, Map::new()).await.unwrap();
        refused(&out, "no desktop to reach");
    }
}

#[tokio::test]
async fn bad_arguments_are_refused_and_nothing_is_done() {
    let s = session();
    for arguments in [
        json!({"address": TERMINAL}),
        json!({"action": "click", "x": 1, "y": 1}),
        json!({"action": "wave", "address": TERMINAL}),
        json!({"action": "click", "address": "0x1\"})", "x": 1, "y": 1}),
        json!({"action": "click", "address": TERMINAL, "y": 1}),
        json!({"action": "click", "address": TERMINAL, "x": -1, "y": 1}),
        json!({"action": "click", "address": TERMINAL, "x": 1.5, "y": 1}),
        json!({"action": "click", "address": TERMINAL, "x": 1, "y": 1, "button": "side"}),
        json!({"action": "click", "address": TERMINAL, "x": 1, "y": 1, "double": "yes"}),
        json!({"action": "scroll", "address": TERMINAL, "x": 1, "y": 1, "amount": 0}),
        json!({"action": "type", "address": TERMINAL}),
        json!({"action": "type", "address": TERMINAL, "text": "a\u{1b}b"}),
        json!({"action": "key", "address": TERMINAL, "keys": "hyper+x"}),
        json!({"action": "key", "address": TERMINAL, "keys": "two words"}),
    ] {
        let result = Registry::builtin()
            .call(&s, "desktop_input", args(arguments.clone()))
            .await;
        assert!(
            matches!(result, Err(CallError::InvalidArguments(_))),
            "{arguments}: {result:?}"
        );
    }
    assert!(done(&s).is_empty());
}

#[tokio::test]
async fn window_positions_become_desktop_positions() {
    let s = session();
    let out = input(&s, json!({"action": "click", "x": 10, "y": 20})).await;
    assert!(!out.is_error, "{}", said(&out));
    assert_eq!(done(&s), ["focus 0xaaa1", "move 210 46", "click left 1"]);
}

#[tokio::test]
async fn each_action_sends_what_it_says() {
    let s = session();
    for arguments in [
        json!({"action": "click", "x": 0, "y": 0, "button": "right", "double": true}),
        json!({"action": "move", "x": 999, "y": 799}),
        json!({"action": "scroll", "x": 5, "y": 5, "direction": "up", "amount": 4}),
        json!({"action": "key", "keys": "ctrl+shift+t"}),
        json!({"action": "key", "keys": "enter"}),
        json!({"action": "type", "text": "hello"}),
    ] {
        let out = input(&s, arguments).await;
        assert!(!out.is_error, "{}", said(&out));
    }
    assert_eq!(
        sent(&s),
        [
            "click right 2",
            "scroll -4 0",
            "key ctrl+shift t",
            "key  Return",
            "type hello",
        ]
    );
}

#[tokio::test]
async fn a_point_outside_the_window_moves_nothing() {
    let s = session();
    for (x, y) in [(1000, 0), (0, 800)] {
        let out = input(&s, json!({"action": "click", "x": x, "y": y})).await;
        refused(&out, "outside the window");
    }
    assert!(done(&s).is_empty());
}

#[tokio::test]
async fn password_managers_get_no_input() {
    let s = session();
    let out = input(
        &s,
        json!({"action": "type", "address": SECRETS, "text": "x"}),
    )
    .await;
    refused(&out, "password manager");
    // One that renamed itself is known by the class it opened with.
    s.desktop.state().windows[0].initial_class = "1Password".to_owned();
    let out = input(&s, json!({"action": "click", "x": 1, "y": 1})).await;
    refused(&out, "password manager");
    assert!(done(&s).is_empty());
}

/// The tool refuses a password manager itself, not only through the user's limits.
#[tokio::test]
async fn password_managers_are_refused_without_any_limits_too() {
    struct Open(Arc<FakeDesktop>);
    impl Admit for Open {
        fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
            Box::pin(async { Ok(Arc::new(AgentScreen { stopped: false }) as Arc<dyn Screen>) })
        }
        fn user_desktop(&self) -> Option<&dyn UserDesktop> {
            Some(self.0.as_ref())
        }
        fn desktop_input(&self) -> bool {
            true
        }
    }
    let s = Open(session().desktop);
    let arguments = args(json!({"action": "type", "address": SECRETS, "text": "x"}));
    let out = Registry::builtin()
        .call(&s, "desktop_input", arguments)
        .await
        .unwrap();
    refused(&out, "password manager");
    assert!(s.0.state().done.is_empty());
}

#[tokio::test]
async fn a_window_that_is_gone_gets_nothing() {
    let s = session();
    let out = input(
        &s,
        json!({"action": "type", "address": "0xdead", "text": "x"}),
    )
    .await;
    refused(&out, "there is no window");
    assert!(done(&s).is_empty());
}

#[tokio::test]
async fn nothing_is_sent_to_a_window_that_did_not_get_focus() {
    let s = session();
    {
        let mut state = s.desktop.state();
        state.focus_fails = true;
        state.active = Some(ELSEWHERE.to_owned());
    }
    for arguments in [
        json!({"action": "type", "text": "x"}),
        json!({"action": "key", "keys": "Return"}),
        json!({"action": "click", "x": 1, "y": 1}),
    ] {
        refused(&input(&s, arguments).await, "doesn't have focus");
    }
    assert!(
        done(&s).iter().all(|d| d.starts_with("focus")),
        "{:?}",
        done(&s)
    );
}

#[tokio::test]
async fn nothing_is_clicked_if_another_window_is_under_the_pointer() {
    let s = session();
    s.desktop.state().under_pointer = Some(ELSEWHERE.to_owned());
    refused(
        &input(&s, json!({"action": "click", "x": 1, "y": 1})).await,
        "doesn't have focus",
    );
    assert!(sent(&s).is_empty());
}

#[tokio::test]
async fn typing_stops_when_focus_moves_away() {
    let s = session();
    s.desktop.state().steals_after_input = Some(ELSEWHERE.to_owned());
    let text = "a".repeat(80);
    let out = input(&s, json!({"action": "type", "text": text})).await;
    refused(&out, "32 of 80 characters were typed");
    assert_eq!(sent(&s), [format!("type {}", "a".repeat(32))]);
}

#[tokio::test]
async fn a_floating_window_over_the_point_is_not_clicked_through() {
    let s = session();
    {
        let mut state = s.desktop.state();
        let mut over = window("0xf10a", "mpv", 200, 100, "1");
        over.floating = true;
        state.windows.push(over);
    }
    refused(
        &input(&s, json!({"action": "click", "x": 5, "y": 5})).await,
        "floating mpv window",
    );
    assert!(sent(&s).is_empty());
    let out = input(&s, json!({"action": "click", "x": 500, "y": 5})).await;
    assert!(!out.is_error, "{}", said(&out));
}

#[tokio::test]
async fn the_desktops_own_shortcuts_are_not_pressed() {
    let s = session();
    for keys in ["super+Return", "alt+Tab", "ctrl+alt+F2"] {
        refused(
            &input(&s, json!({"action": "key", "keys": keys})).await,
            "shortcut of the desktop",
        );
    }
    assert!(done(&s).is_empty());
}

#[tokio::test]
async fn a_stop_or_a_locked_desktop_sends_nothing() {
    let s = Session {
        stopped: true,
        ..session()
    };
    refused(
        &input(&s, json!({"action": "type", "text": "x"})).await,
        "Stopped by the user",
    );
    assert!(done(&s).is_empty());

    let s = session();
    s.desktop.state().locked = true;
    refused(
        &input(&s, json!({"action": "type", "text": "x"})).await,
        "locked",
    );
    assert!(done(&s).is_empty());
}

#[tokio::test]
async fn the_users_limits_apply_to_the_window_named() {
    let s = limited(Allow {
        read_only: true,
        ..Allow::default()
    });
    refused(
        &input(&s, json!({"action": "type", "text": "x"})).await,
        "read-only",
    );
    assert!(!call(&s, "desktop_windows", json!({})).await.is_error);

    let s = limited(Allow {
        apps: Some(["kitty".to_owned()].into()),
        ..Allow::default()
    });
    refused(
        &input(&s, json!({"action": "type", "text": "x"})).await,
        "foot isn't an app",
    );
    assert!(done(&s).is_empty());

    // A site limit can't be kept to in the user's own browser.
    let s = limited(Allow {
        sites: Some(["example.com".to_owned()].into()),
        ..Allow::default()
    });
    refused(
        &input(
            &s,
            json!({"action": "type", "address": ELSEWHERE, "text": "x"}),
        )
        .await,
        "which sites",
    );
    assert!(done(&s).is_empty());
    assert!(
        !input(&s, json!({"action": "type", "text": "x"}))
            .await
            .is_error
    );
}

#[tokio::test]
async fn the_log_keeps_no_typed_text() {
    let s = session();
    for arguments in [
        json!({"action": "type", "text": "hunter2!"}),
        json!({"action": "key", "keys": "h"}),
        json!({"action": "key", "keys": "ctrl+l"}),
        json!({"action": "type", "text": "ok", "password": "hunter2!"}),
    ] {
        input(&s, arguments).await;
    }
    let logged = s.logged.lock().unwrap();
    assert!(!format!("{logged:?}").contains("hunter2"), "{logged:?}");
    assert_eq!(logged[0]["text"], json!({"characters": 8}));
    assert_eq!(logged[0]["address"], json!(TERMINAL));
    assert_eq!(logged[1]["keys"], json!({"characters": 1}));
    assert_eq!(logged[2]["keys"], json!("ctrl+l"));
}

#[tokio::test]
async fn the_window_list_says_what_is_in_view_and_hides_secret_titles() {
    let out = call(&session(), "desktop_windows", json!({})).await;
    let listed: Value = serde_json::from_str(&said(&out)).unwrap();
    assert_eq!(listed["monitors"][0]["size"], json!([3072, 1728]));
    assert_eq!(
        listed["windows"][0],
        json!({
            "address": TERMINAL, "class": "foot", "title": "title of foot", "workspace": "1",
            "at": [200, 26], "size": [1000, 800], "focused": false, "xwayland": false,
            "in_view": true,
        })
    );
    assert_eq!(listed["windows"][1]["title"], "(hidden)");
    assert_eq!(listed["windows"][2]["in_view"], false);
}

#[tokio::test]
async fn screenshots_are_fitted_and_say_how_their_pixels_map() {
    let s = session();
    s.desktop.state().windows.remove(1);
    let out = call(&s, "desktop_screenshot", json!({})).await;
    assert!(!out.is_error, "{}", said(&out));
    assert!(said(&out).starts_with("1920x1080 picture of the whole desktop"));
    assert!(said(&out).contains("px / 0.6250"));

    let out = call(&s, "desktop_screenshot", json!({"window": TERMINAL})).await;
    assert!(said(&out).starts_with("1000x800 picture"), "{}", said(&out));
    let captured = s.desktop.state().captured.clone();
    assert_eq!(captured[1].0, window(TERMINAL, "foot", 200, 1000, "1").rect);
    assert!((captured[1].1 - 1.0).abs() < f64::EPSILON);

    for (arguments, why) in [
        (json!({"window": ELSEWHERE}), "no monitor is showing"),
        (json!({"window": "0xdead"}), "no window"),
        (json!({"output": "HDMI-9"}), "no monitor called"),
    ] {
        refused(&call(&s, "desktop_screenshot", arguments).await, why);
    }
}

#[tokio::test]
async fn a_password_manager_in_view_is_never_captured() {
    let s = session();
    for arguments in [
        json!({}),
        json!({"output": "eDP-1"}),
        json!({"window": SECRETS}),
    ] {
        refused(
            &call(&s, "desktop_screenshot", arguments).await,
            "password manager",
        );
    }
    assert!(s.desktop.state().captured.is_empty());
    // A window it doesn't reach into can still be captured.
    assert!(
        !call(&s, "desktop_screenshot", json!({"window": TERMINAL}))
            .await
            .is_error
    );
}

/// The adapter's queries and dispatchers, over a fake Hyprland's IPC socket.
#[tokio::test]
async fn the_hyprland_adapter_reads_and_dispatches() {
    let runtime = tempfile::tempdir().unwrap();
    let instance = runtime.path().join("hypr/test");
    std::fs::create_dir_all(&instance).unwrap();
    let listener = UnixListener::bind(instance.join(".socket.sock")).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let heard = asked.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut buffer = [0; 1024];
            let n = stream.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..n]).into_owned();
            let reply = match request.as_str() {
                "j/clients" => json!([{
                    "address": "0xab", "class": "foot", "initialClass": "foot", "title": "t",
                    "workspace": {"name": "1"}, "at": [210, 36], "size": [640, 480],
                    "focusHistoryID": 0, "xwayland": false, "floating": true, "fullscreen": 0,
                    "mapped": true, "hidden": false,
                }])
                .to_string(),
                "j/monitors" => json!([{
                    "name": "DP-1", "width": 3840, "height": 2160, "x": 0, "y": 0,
                    "scale": 1.25, "transform": 1, "focused": true,
                    "activeWorkspace": {"name": "1"}, "specialWorkspace": {"name": ""},
                }])
                .to_string(),
                "j/activewindow" => json!({"address": "0xab"}).to_string(),
                "j/locked" => json!({"locked": false}).to_string(),
                "j/cursorpos" => json!({"x": 5, "y": 6}).to_string(),
                "j/binds" => json!([{"modmask": 64, "key": "Q"}]).to_string(),
                _ => "ok".to_owned(),
            };
            heard.lock().unwrap().push(request);
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });
    let desktop = adapters::user_desktop(
        Some(&runtime.path().join("wayland-1")),
        Some("test".as_ref()),
    )
    .unwrap();

    let windows = desktop.windows().await.unwrap();
    assert_eq!(windows[0].address, "0xab");
    assert_eq!(
        windows[0].rect,
        Rect {
            x: 210,
            y: 36,
            width: 640,
            height: 480
        }
    );
    assert!(windows[0].focused && windows[0].floating && !windows[0].fullscreen);
    let monitor = &desktop.monitors().await.unwrap()[0];
    assert_eq!((monitor.rect.width, monitor.rect.height), (1728, 3072));
    assert_eq!(
        desktop.active_window().await.unwrap().as_deref(),
        Some("0xab")
    );
    assert!(!desktop.locked().await.unwrap());
    assert_eq!(desktop.pointer().await.unwrap(), (5, 6));
    assert_eq!(desktop.shortcuts().await.unwrap()[0].modmask, 64);
    desktop.focus("0xab".to_owned()).await.unwrap();
    desktop.move_pointer(10, 20).await.unwrap();
    assert!(desktop.focus("0xab\"})".to_owned()).await.is_err());
    let asked = asked.lock().unwrap();
    assert_eq!(
        asked[asked.len() - 2..],
        [
            "/dispatch hl.dsp.focus({window = \"address:0xab\"})",
            "/dispatch hl.dsp.cursor.move({x = 10, y = 20})",
        ]
    );
    assert!(adapters::user_desktop(Some(runtime.path()), None).is_none());
}

#[test]
fn key_names_are_read_as_keysyms() {
    let read = |keys: &str| Combo::parse(keys).map(|c| (c.modifiers.join("+"), c.key));
    let is = |m: &str, k: &str| Ok((m.to_owned(), k.to_owned()));
    assert_eq!(read("ctrl+l"), is("ctrl", "l"));
    assert_eq!(read("Control+Shift+PageDown"), is("ctrl+shift", "Next"));
    assert_eq!(read("ctrl++"), is("ctrl", "plus"));
    assert_eq!(read("f5"), is("", "F5"));
    assert!(read("").is_err());
    assert!(read("ctrl+a;b").is_err());
}
