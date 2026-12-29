//! The registry of tools and the guard every tool call goes through.

use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use domain::limits::{
    Action, BROWSER, Refusal as LimitRefusal, is_browser, is_password_manager, normalize_site,
};
use ports::{BoxFuture, Png, Screen, TakeOverOutcome, UserDesktop, Workflows};
use serde_json::{Map, Value};

use crate::args;
use crate::recording::{self, Recording};
use crate::settle::Settle;
use crate::{
    batch, click, controls, downloads, drag, focus_window, forget_workflow, key, launch_app,
    mouse_down, mouse_up, r#move, open_url, press_control, read_clipboard, read_screen,
    release_screen, request_takeover, run_workflow, save_workflow, screenshot, scroll, tab, tabs,
    r#type, wait_for, windows,
};
// FORK PATCH: #2: the tools for the user's real desktop.
use crate::{desktop_input, desktop_screenshot, desktop_windows};

/// Every tool, one line each: `&screenshot::Screenshot,`. A tool's file is
/// `src/<name>.rs` and its `mod` line is in `lib.rs`.
const TOOLS: &[&dyn Tool] = &[
    &screenshot::Screenshot,
    &launch_app::LaunchApp,
    &click::Click,
    &r#move::Move,
    &r#type::Type,
    &key::Key,
    &scroll::Scroll,
    &drag::Drag,
    // FORK PATCH: #3: hold and release pointer buttons across tool calls.
    &mouse_down::MouseDown,
    &mouse_up::MouseUp,
    &open_url::OpenUrl,
    &save_workflow::SaveWorkflow,
    &run_workflow::RunWorkflow,
    &forget_workflow::ForgetWorkflow,
    &controls::Controls,
    &read_screen::ReadScreen,
    &press_control::PressControl,
    &release_screen::ReleaseScreen,
    &downloads::Downloads,
    &wait_for::WaitFor,
    &request_takeover::RequestTakeOver,
    &read_clipboard::ReadClipboard,
    &tabs::Tabs,
    &tab::Tab,
    &windows::Windows,
    &focus_window::FocusWindow,
    // FORK PATCH: #2: the user's real desktop.
    &desktop_screenshot::DesktopScreenshot,
    &desktop_windows::DesktopWindows,
    &desktop_input::DesktopInputTool,
    &batch::Batch,
];

/// One MCP tool. Private to this crate: callers go through [`Registry::call`].
pub(crate) trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn spec(&self) -> ToolSpec;
    /// What `tools/list` says about the tool to `session`. A tool whose
    /// description depends on the session's state overrides this and
    /// [`Tool::varies`]; the default is [`Tool::spec`].
    fn spec_for(&self, session: &dyn Admit) -> ToolSpec {
        let _ = session;
        self.spec()
    }
    /// Whether [`Tool::spec_for`] can differ from [`Tool::spec`].
    fn varies(&self) -> bool {
        false
    }
    /// What the tool does, as the user's limits see it. Unless it says
    /// otherwise, a tool gives input to the app in front.
    fn effect(&self) -> Effect {
        Effect::Input
    }
    /// The answer while there is no session, for a tool that then has nothing
    /// to do: such a call opens none.
    fn without_session(&self) -> Option<ToolOutput> {
        None
    }
    /// Whether calling this tool needs the session's live view (silently
    /// re-acquiring a slot if previously released). `release_screen` returns
    /// `false`.
    fn needs_view(&self) -> bool {
        true
    }
    /// Runs the tool on the caller's screen. Tools composed of other tool calls
    /// override [`Tool::call_guarded`] instead.
    fn call<'a>(
        &'a self,
        _screen: &'a dyn Screen,
        _args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        let name = self.name().to_owned();
        Box::pin(async move { Err(CallError::UnknownTool(name)) })
    }
    /// Whether the tool takes `screenshot`: true ends a call that worked with
    /// a screenshot taken after it, by the guard, as a call of its own. Its
    /// schema says so with [`crate::args::screenshot_schema`].
    fn takes_screenshot(&self) -> bool {
        false
    }
    /// Whether a tool that [takes `screenshot`](Tool::takes_screenshot)
    /// takes one when the call doesn't say. Its schema says so with
    /// [`crate::args::screenshot_on_schema`].
    fn screenshot_by_default(&self) -> bool {
        false
    }
    /// Runs the call the guard let through on `screen`. A tool made of other
    /// tools' calls overrides this to make each of them through `guard`, as
    /// a call of its own; the default is [`Tool::call`], without the
    /// `screenshot` of a tool that [takes one](Tool::takes_screenshot).
    fn call_guarded<'a>(
        &'a self,
        screen: &'a dyn Screen,
        guard: &'a Guard<'a>,
        mut args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        let _ = guard;
        Box::pin(async move {
            if self.takes_screenshot() {
                args::flag(&args, "screenshot")?;
                args.remove("screenshot");
            }
            self.call(screen, args).await
        })
    }
    /// The call's arguments as the action log keeps them: anything that can
    /// hold a secret is replaced by its length. Pure.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        args.clone()
    }
}

/// FORK PATCH: #5: what `tools/list` says about `tool` to `session`: with
/// screenshots after actions on, its `screenshot` argument is on by default.
fn listed(tool: &dyn Tool, session: &dyn Admit) -> ToolSpec {
    let mut spec = tool.spec_for(session);
    if !session.screenshot_after_actions()
        || !tool.takes_screenshot()
        || tool.screenshot_by_default()
    {
        return spec;
    }
    if let Some(Value::Object(properties)) = spec.input_schema.get_mut("properties") {
        properties.insert("screenshot".to_owned(), args::screenshot_on_schema());
    }
    if spec.description.contains(args::INPUT_HINT) {
        spec.description = spec
            .description
            .replace(args::INPUT_HINT, args::INPUT_HINT_SHOT_ON)
            .into();
    }
    spec
}

/// What a tool does, as the user's limits see it (`domain::limits::Action`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// It only reads the screen.
    Look,
    /// It gives input to the app whose window is in front.
    Input,
    /// FORK PATCH: #2: it gives input to the window of the user's desktop
    /// that its `address` argument names.
    UserInput,
    /// It starts the program in its `app` argument.
    Launch,
    /// It opens the page in its `url` argument in the browser.
    Open,
    /// The user's limits don't check the call itself (no `Action` is asked,
    /// and read-only mode lets it through): it gives no input of its own,
    /// or each call it makes is checked on its own. The session's admission
    /// (stop, take-over) still applies.
    Unchecked,
}

/// What `tools/list` says about a tool.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: Cow<'static, str>,
    /// A JSON Schema object for the tool's arguments.
    pub input_schema: Map<String, Value>,
}

impl ToolSpec {
    pub(crate) fn new(
        name: &'static str,
        description: impl Into<Cow<'static, str>>,
        schema: Value,
    ) -> Self {
        Self {
            name,
            description: description.into(),
            input_schema: schema.as_object().cloned().unwrap_or_default(),
        }
    }
}

/// Lets a session's tool calls through to its screen, and keeps its action
/// log. The daemon implements it with the session's lifecycle; the guard asks
/// it before every call and tells it how every call went.
pub trait Admit: Send + Sync {
    /// The session's screen, if a tool may use it now; otherwise why not, in
    /// words for the agent.
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>>;
    /// Whether the limits the user has set allow `action` now; if not,
    /// why. Asked at every call, once the session has let it through.
    fn allows(&self, action: Action<'_>) -> Result<(), LimitRefusal> {
        let _ = action;
        Ok(())
    }
    /// [`Admit::admit`], saying whether a refusal is the user's stop.
    fn admit_call(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, Refusal>> {
        Box::pin(async move {
            self.admit().await.map_err(|why| Refusal {
                why,
                stopped: false,
            })
        })
    }
    /// Like [`Admit::admit_call`], when `needs_view` is `false` (for
    /// `release_screen`) the session does not re-acquire a released live-view
    /// slot.
    fn admit_call_for(&self, needs_view: bool) -> BoxFuture<'_, Result<Arc<dyn Screen>, Refusal>> {
        let _ = needs_view;
        self.admit_call()
    }
    /// Releases the session's live-view slot on the user's desktop so another
    /// waiting session can use it, keeping this session alive. Idempotent.
    fn release_screen(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    /// Asks the user to take over this session's screen for `reason` and waits
    /// up to `timeout` for handback, decline, stop, or timeout.
    fn request_takeover(
        &self,
        reason: String,
        timeout: Duration,
    ) -> BoxFuture<'_, Result<TakeOverOutcome, String>> {
        let _ = (reason, timeout);
        Box::pin(async { Err("takeover requests are not supported in this session".to_owned()) })
    }
    /// Whether there is a session yet: it opens with the first call that is
    /// admitted.
    fn has_session(&self) -> bool {
        true
    }
    /// A call is over: it goes in the session's action log.
    fn log(&self, call: &Call<'_>) {
        let _ = call;
    }
    /// Where this session's steps are recorded; `None`: nowhere.
    fn recording(&self) -> Option<&Recording> {
        None
    }
    /// Where saved workflows are kept; `None`: nowhere.
    fn workflows(&self) -> Option<&dyn Workflows> {
        None
    }
    /// How a workflow's replay waits for the screen to settle after each
    /// step.
    fn settle(&self) -> Settle {
        Settle::REPLAY
    }
    /// FORK PATCH: #2: the user's real desktop; `None`: none to reach.
    fn user_desktop(&self) -> Option<&dyn UserDesktop> {
        None
    }
    /// FORK PATCH: #2: whether the user's configuration turns `desktop_input`
    /// on. Off unless it says so.
    fn desktop_input(&self) -> bool {
        false
    }
    /// FORK PATCH: #5: whether the user's configuration makes an input call
    /// that doesn't say `screenshot` end with one. Off unless it says so.
    fn screenshot_after_actions(&self) -> bool {
        false
    }
}

/// Why a session's call wasn't let through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// In words for the agent.
    pub why: String,
    /// The user stopped the agent.
    pub stopped: bool,
}

/// One tool call, as the action log keeps it.
#[derive(Clone, Debug, PartialEq)]
pub struct Call<'a> {
    /// When it came in.
    pub time: SystemTime,
    /// The tool's name, as the agent gave it.
    pub tool: &'a str,
    /// Its arguments as [`Tool::logged`] keeps them; `None` for a tool that
    /// doesn't exist, whose arguments nothing vouches for.
    pub arguments: Option<Map<String, Value>>,
    pub result: Outcome,
    /// The picture the agent got, if the call gave it one.
    pub picture: Option<Png>,
}

/// How a call ended, as the action log says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    /// The tool failed, or the call was refused for a reason other than a stop.
    Error,
    /// Refused, or ended, by the user's stop.
    Stopped,
    /// An unknown tool, or bad arguments.
    Invalid,
}

impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Error => "error",
            Outcome::Stopped => "stopped",
            Outcome::Invalid => "invalid",
        }
    }
}

/// One piece of a tool's result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Image(Png),
}

/// A tool's result. `is_error` results go back to the agent as a failed tool
/// call it can read and act on, not as a protocol error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOutput {
    pub content: Vec<Content>,
    pub is_error: bool,
}

impl ToolOutput {
    /// A call that worked, and what the agent should know about it.
    pub fn text(what: impl Into<String>) -> Self {
        Self {
            content: vec![Content::Text(what.into())],
            is_error: false,
        }
    }

    /// A failed call, and what the agent should know about it.
    pub fn error(why: impl Into<String>) -> Self {
        Self {
            content: vec![Content::Text(why.into())],
            is_error: true,
        }
    }

    /// All text blocks joined by spaces.
    pub(crate) fn joined_text(&self) -> String {
        self.content
            .iter()
            .filter_map(|c| match c {
                Content::Text(text) => Some(text.as_str()),
                Content::Image(_) => None,
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Why a call couldn't be made at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallError {
    UnknownTool(String),
    InvalidArguments(String),
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CallError::UnknownTool(name) => write!(f, "unknown tool: {name}"),
            CallError::InvalidArguments(why) => write!(f, "invalid arguments: {why}"),
        }
    }
}

impl std::error::Error for CallError {}

/// The tools an agent session can call.
pub struct Registry {
    tools: &'static [&'static dyn Tool],
}

impl Registry {
    /// Every tool in [`TOOLS`].
    pub fn builtin() -> Self {
        Self { tools: TOOLS }
    }

    #[cfg(test)]
    fn with(tools: &'static [&'static dyn Tool]) -> Self {
        Self { tools }
    }

    /// The tools, in registry order, as they are with no session.
    pub fn list(&self) -> Vec<ToolSpec> {
        self.tools.iter().map(|t| t.spec()).collect()
    }

    /// The tools, in registry order, for `session`'s `tools/list`.
    pub fn list_for(&self, session: &dyn Admit) -> Vec<ToolSpec> {
        self.tools.iter().map(|t| listed(*t, session)).collect()
    }

    /// The tools whose [`Registry::list_for`] entry can differ from their
    /// [`Registry::list`] one, by their place in registry order, as they
    /// are for `session`.
    pub fn varying_for(&self, session: &dyn Admit) -> Vec<(usize, ToolSpec)> {
        self.tools
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.varies() || (session.screenshot_after_actions() && t.takes_screenshot())
            })
            .map(|(i, t)| (i, listed(*t, session)))
            .collect()
    }

    /// Whether tool `name` only reads the screen, which read-only mode
    /// allows: `readOnlyHint` in `tools/list`.
    pub fn only_reads(&self, name: &str) -> bool {
        self.tools
            .iter()
            .any(|t| t.name() == name && t.effect() == Effect::Look)
    }

    /// The guard: every tool call goes through here and nowhere else. Checks
    /// that apply to every tool (stop, take-over, limits, the action log)
    /// belong in this function, not in the tools. A call the session doesn't
    /// let through, or the user's limits don't allow, gets a failed result that
    /// says why, and the tool never runs.
    /// One stopped on the way gets what [`Screen::end_call`] says instead of
    /// its result; otherwise [`Screen::note`] is added to it. Every call,
    /// whatever became of it, goes in the session's action log before the
    /// agent has its answer; one whose agent went away before it ended, as an
    /// error. A call that worked and asked for `screenshot` is followed by
    /// one, a call of its own, whose image ends the answer.
    pub async fn call(
        &self,
        session: &dyn Admit,
        name: &str,
        args: Map<String, Value>,
    ) -> Result<ToolOutput, CallError> {
        // FORK PATCH: #5: only the agent's own call takes the default: the
        // calls `batch` and `run_workflow` make go through [`Guard`].
        let shot_default = session.screenshot_after_actions();
        self.call_logged_mode(session, name, args, true, shot_default)
            .await
            .0
    }

    /// The tool called `name`.
    pub(crate) fn tool(&self, name: &str) -> Option<&'static dyn Tool> {
        self.tools.iter().find(|t| t.name() == name).copied()
    }

    /// [`Registry::call`], and how the call went, as its log record says.
    async fn call_logged(
        &self,
        session: &dyn Admit,
        name: &str,
        args: Map<String, Value>,
    ) -> (Result<ToolOutput, CallError>, Outcome) {
        self.call_logged_mode(session, name, args, true, false)
            .await
    }

    async fn call_logged_mode(
        &self,
        session: &dyn Admit,
        name: &str,
        args: Map<String, Value>,
        settle: bool,
        shot_default: bool,
    ) -> (Result<ToolOutput, CallError>, Outcome) {
        let tool = self.tool(name);
        // A screenshot after the call, which the tool checks it may take.
        let shot = tool.is_some_and(|t| {
            t.takes_screenshot()
                && match args.get("screenshot") {
                    None | Some(Value::Null) => t.screenshot_by_default() || shot_default,
                    Some(shot) => shot == &Value::Bool(true),
                }
        });
        let mut record = Record {
            session,
            call: Call {
                time: SystemTime::now(),
                tool: name,
                arguments: tool.map(|t| t.logged(&args)),
                result: Outcome::Error,
                picture: None,
            },
        };
        let (answer, result) = match tool {
            // A `screenshot` that isn't true, false or null is bad arguments
            // before anything else, so it is never read as one or the other.
            Some(tool) if tool.takes_screenshot() => match args::flag(&args, "screenshot") {
                Ok(_) => run(self, tool, name, session, args, settle).await,
                Err(e) => (Err(e), Outcome::Invalid),
            },
            Some(tool) => run(self, tool, name, session, args, settle).await,
            None => (
                Err(CallError::UnknownTool(name.to_owned())),
                Outcome::Invalid,
            ),
        };
        record.call.result = result;
        record.call.picture = match &answer {
            Ok(output) if result == Outcome::Ok => output.content.iter().find_map(|c| match c {
                Content::Image(png) => Some(png.clone()),
                Content::Text(_) => None,
            }),
            _ => None,
        };
        drop(record);
        match answer {
            Ok(output) if shot && result == Outcome::Ok => {
                (Ok(self.then_screenshot(session, output).await), result)
            }
            answer => (answer, result),
        }
    }

    /// `output`, of a call that worked and asked for a screenshot after it,
    /// with that screenshot: a call of its own, through the guard, once the
    /// call is over and logged.
    fn then_screenshot<'a>(
        &'a self,
        session: &'a dyn Admit,
        mut output: ToolOutput,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let shot = match self.call_logged(session, "screenshot", Map::new()).await.0 {
                Ok(shot) => shot,
                Err(e) => ToolOutput::error(e.to_string()),
            };
            output.is_error = shot.is_error;
            output.content.extend(shot.content);
            output
        })
    }
}

/// The guard, as a tool made of other tools' calls sees it: each call made
/// through it is checked and logged exactly as the agent's own would be.
pub(crate) struct Guard<'a> {
    registry: &'a Registry,
    session: &'a dyn Admit,
    /// One of its calls was refused or ended by the user's stop.
    stopped: AtomicBool,
    /// Optional rewritten arguments for workflow recording (e.g. `press_control`
    /// canonicalizing a volatile `id` into an unambiguous `name`).
    recorded_args: Mutex<Option<Map<String, Value>>>,
}

impl<'a> Guard<'a> {
    /// Calls tool `name` with `args` through the guard.
    pub(crate) fn call<'b>(
        &'b self,
        name: &'b str,
        args: Map<String, Value>,
    ) -> BoxFuture<'b, Result<ToolOutput, CallError>> {
        self.call_mode(name, args, true)
    }

    /// Calls tool `name` through the guard without waiting for the screen to
    /// settle after input (for intermediate steps of a `batch`).
    pub(crate) fn call_fast<'b>(
        &'b self,
        name: &'b str,
        args: Map<String, Value>,
    ) -> BoxFuture<'b, Result<ToolOutput, CallError>> {
        self.call_mode(name, args, false)
    }

    fn call_mode<'b>(
        &'b self,
        name: &'b str,
        args: Map<String, Value>,
        settle: bool,
    ) -> BoxFuture<'b, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            let (answer, result) = self
                .registry
                .call_logged_mode(self.session, name, args, settle, false)
                .await;
            if result == Outcome::Stopped {
                self.stopped.store(true, Ordering::SeqCst);
            }
            answer
        })
    }

    /// The tool called `name`.
    pub(crate) fn tool(&self, name: &str) -> Option<&'static dyn Tool> {
        self.registry.tool(name)
    }

    /// The session the calls are made for.
    pub(crate) fn session(&self) -> &'a dyn Admit {
        self.session
    }

    /// Whether a call made through this guard was stopped by the user.
    pub(crate) fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Replaces the arguments recorded for this call if it succeeds.
    pub(crate) fn set_recorded_args(&self, args: Map<String, Value>) {
        let mut slot = self
            .recorded_args
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(args);
    }

    fn take_recorded_args(&self) -> Option<Map<String, Value>> {
        self.recorded_args
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Appends a guarded `screenshot` call's content to `output`.
    pub(crate) fn with_screenshot<'b>(
        &'b self,
        mut output: ToolOutput,
    ) -> BoxFuture<'b, ToolOutput> {
        Box::pin(async move {
            let shot = match self.call("screenshot", Map::new()).await {
                Ok(shot) => shot,
                Err(e) => ToolOutput::error(e.to_string()),
            };
            output.is_error |= shot.is_error;
            output.content.extend(shot.content);
            output
        })
    }
}

/// Whether the user's limits allow a call of a tool that does `effect`
/// with `args`, on `screen`, now. Arguments a tool won't take are let
/// through to it, which refuses them, unless a limit refuses the call first.
async fn allowed(
    effect: Effect,
    session: &dyn Admit,
    screen: &dyn Screen,
    args: &Map<String, Value>,
) -> Result<(), LimitRefusal> {
    let text = |name: &str| args.get(name).and_then(Value::as_str).unwrap_or_default();
    match effect {
        Effect::Look => session.allows(Action::Look),
        Effect::Input => {
            let app = screen.front_app().await;
            session.allows(Action::Input {
                app: app.as_deref(),
            })
        }
        Effect::UserInput => {
            // The limits are asked about the window the input is for, on the
            // user's desktop, not about the app on the agent's screen.
            let window = match session.user_desktop() {
                Some(desktop) => desktop
                    .windows()
                    .await
                    .ok()
                    .and_then(|all| all.into_iter().find(|w| w.address == text("address"))),
                None => None,
            };
            let app = window
                .as_ref()
                .map(|w| w.password_manager().unwrap_or(&w.class));
            session.allows(Action::Input { app })
        }
        Effect::Launch => {
            session.allows(Action::Launch {
                program: text("app"),
            })?;
            // A password manager or a browser started by a program that is
            // allowed, such as a terminal or a shell, is refused too.
            launched_by_args(args)
        }
        Effect::Open => {
            let host = normalize_site(text("url")).unwrap_or_default();
            session.allows(Action::Open { host: &host })
        }
        Effect::Unchecked => Ok(()),
    }
}

/// Refuses a launch whose arguments name a password manager or a browser
/// (which would skip the proxy): each word of each argument is taken as a
/// program, whose file name counts.
fn launched_by_args(args: &Map<String, Value>) -> Result<(), LimitRefusal> {
    let words = args
        .get("args")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .flat_map(str::split_whitespace);
    for word in words {
        let name = word.rsplit('/').next().unwrap_or(word);
        if is_password_manager(name) {
            return Err(LimitRefusal::PasswordManager {
                name: name.to_owned(),
            });
        }
        if is_browser(name) && name != BROWSER {
            return Err(LimitRefusal::Browser {
                program: name.to_owned(),
            });
        }
    }
    Ok(())
}

/// A call's record: logged when the call ends, or when it is dropped
/// unfinished.
struct Record<'a> {
    session: &'a dyn Admit,
    call: Call<'a>,
}

impl Drop for Record<'_> {
    fn drop(&mut self) {
        self.session.log(&self.call);
    }
}

/// Routes [`Screen::act`] to [`Screen::act_fast`] and [`Screen::press_control`]
/// to [`Screen::press_control_fast`] for intermediate `batch` steps.
struct FastScreen<'a>(&'a dyn Screen);

impl Screen for FastScreen<'_> {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ports::ScreenError>> {
        self.0.screenshot()
    }

    fn act(&self, action: ports::Action) -> BoxFuture<'_, Result<(), ports::ScreenError>> {
        self.0.act_fast(action)
    }

    fn launch(
        &self,
        app: ports::AppCommand,
    ) -> BoxFuture<'_, Result<ports::Launched, ports::ScreenError>> {
        self.0.launch(app)
    }

    fn allow_input(&self) -> BoxFuture<'_, bool> {
        self.0.allow_input()
    }

    fn press_control(
        &self,
        target: ports::ControlTarget,
        text: Option<String>,
        enter: bool,
    ) -> BoxFuture<'_, Result<ports::PressedControl, ports::ScreenError>> {
        self.0.press_control_fast(target, text, enter)
    }

    fn front_app(&self) -> BoxFuture<'_, Option<String>> {
        self.0.front_app()
    }

    fn read_clipboard(&self) -> BoxFuture<'_, Result<Option<String>, ports::ScreenError>> {
        self.0.read_clipboard()
    }

    fn set_clipboard(&self, text: &str) -> BoxFuture<'_, Result<(), ports::ScreenError>> {
        self.0.set_clipboard(text)
    }
}

/// Runs `tool`, called `name`, if `session` lets it, and says how that
/// went. A recorded tool's call that worked is added to the session's
/// recording, with the reference image taken before the tool acted.
async fn run(
    registry: &Registry,
    tool: &dyn Tool,
    name: &str,
    session: &dyn Admit,
    args: Map<String, Value>,
    settle: bool,
) -> (Result<ToolOutput, CallError>, Outcome) {
    if !session.has_session()
        && let Some(output) = tool.without_session()
    {
        return (Ok(output), Outcome::Ok);
    }
    let screen = match session.admit_call_for(tool.needs_view()).await {
        Ok(screen) => screen,
        Err(refused) => {
            let result = if refused.stopped {
                Outcome::Stopped
            } else {
                Outcome::Error
            };
            return (Ok(ToolOutput::error(refused.why)), result);
        }
    };
    // A call the user's limits refuse is an error in the log, as is any
    // refusal that isn't the user's stop.
    if let Err(why) = allowed(tool.effect(), session, screen.as_ref(), &args).await {
        screen.end_call().await;
        return (Ok(ToolOutput::error(why.to_string())), Outcome::Error);
    }
    // The guard's own look at the target: no call, so not logged or shown.
    let step = match session.recording() {
        Some(recording) if recording::records(name) => {
            let reference = recording::reference(name, &args, screen.as_ref()).await;
            let recorded_args = recording::recorded_args(name, &args, screen.as_ref()).await;
            Some((recording, recorded_args, reference))
        }
        _ => None,
    };
    let guard = Guard {
        registry,
        session,
        stopped: AtomicBool::new(false),
        recorded_args: Mutex::new(None),
    };
    let fast_screen = FastScreen(screen.as_ref());
    let target_screen: &dyn Screen = if settle {
        screen.as_ref()
    } else {
        &fast_screen
    };
    let output = tool.call_guarded(target_screen, &guard, args).await;
    if let Some(why) = screen.end_call().await {
        return (Ok(ToolOutput::error(why)), Outcome::Stopped);
    }
    let result = match &output {
        Ok(_) if guard.stopped.load(Ordering::SeqCst) => Outcome::Stopped,
        Ok(output) if output.is_error => Outcome::Error,
        Ok(_) => Outcome::Ok,
        Err(_) => Outcome::Invalid,
    };
    let output = output.map(|mut output| {
        // A recorded step's answer ends its own text with its number, the
        // one `save_workflow`'s `from_step` takes.
        if let Some((recording, args, reference)) = step.filter(|_| result == Outcome::Ok) {
            let args = guard.take_recorded_args().unwrap_or(args);
            let number = recording.add(name, args, reference);
            numbered(&mut output, number);
        }
        output.content.extend(screen.note().map(Content::Text));
        output
    });
    (output, result)
}

/// Ends the first text of `output` with ` (step {number})`.
fn numbered(output: &mut ToolOutput, number: u64) {
    let first = output.content.iter_mut().find_map(|c| match c {
        Content::Text(text) => Some(text),
        Content::Image(_) => None,
    });
    match first {
        Some(text) => text.push_str(&format!(" (step {number})")),
        None => output
            .content
            .insert(0, Content::Text(format!("(step {number})"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ports::{Action, AppCommand, Launched, ScreenError};
    use std::collections::HashSet;

    /// A session whose screen is ready, or isn't.
    struct Ready(bool);

    struct Blank;

    impl Screen for Blank {
        fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
            Box::pin(async { Ok(Png(Vec::new())) })
        }
        fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
            Box::pin(async { Err(ScreenError("blank".into())) })
        }
        fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
            Box::pin(async { Err(ScreenError("blank".into())) })
        }
    }

    impl Admit for Ready {
        fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
            let ready = self.0;
            Box::pin(async move {
                if ready {
                    Ok(Arc::new(Blank) as Arc<dyn Screen>)
                } else {
                    Err("not yet".to_owned())
                }
            })
        }
    }

    struct Echo;

    impl Tool for Echo {
        fn name(&self) -> &'static str {
            "echo"
        }
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "echo",
                description: "Says its `text` argument back.".into(),
                input_schema: Map::new(),
            }
        }
        fn call<'a>(
            &'a self,
            _screen: &'a dyn Screen,
            args: Map<String, Value>,
        ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
            Box::pin(async move {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CallError::InvalidArguments("`text` is required".into()))?;
                Ok(ToolOutput {
                    content: vec![Content::Text(text.to_owned())],
                    is_error: false,
                })
            })
        }
    }

    #[test]
    fn builtin_tool_names_are_unique() {
        let names: Vec<_> = Registry::builtin().list().iter().map(|t| t.name).collect();
        let unique: HashSet<_> = names.iter().collect();
        assert_eq!(
            names.len(),
            unique.len(),
            "two tools share a name: {names:?}"
        );
    }

    #[tokio::test]
    async fn an_unknown_tool_is_refused_by_the_guard() {
        let err = Registry::builtin()
            .call(&Ready(true), "nope", Map::new())
            .await
            .unwrap_err();
        assert_eq!(err, CallError::UnknownTool("nope".into()));
        assert_eq!(err.to_string(), "unknown tool: nope");
    }

    #[tokio::test]
    async fn the_guard_lists_and_runs_registered_tools() {
        static TOOLS: &[&dyn Tool] = &[&Echo];
        let reg = Registry::with(TOOLS);
        assert_eq!(reg.list(), vec![Echo.spec()]);
        let mut args = Map::new();
        args.insert("text".into(), Value::from("hi"));
        let out = reg.call(&Ready(true), "echo", args.clone()).await.unwrap();
        assert_eq!(out.content, vec![Content::Text("hi".into())]);
        assert_eq!(
            reg.call(&Ready(true), "echo", Map::new()).await,
            Err(CallError::InvalidArguments("`text` is required".into()))
        );
        assert_eq!(
            reg.call(&Ready(false), "echo", args).await,
            Ok(ToolOutput::error("not yet"))
        );
    }
}
