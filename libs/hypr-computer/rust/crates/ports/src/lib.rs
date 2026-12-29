//! What hypr-computer needs from the outside world, as traits.
//!
//! The daemon and the tools depend on these traits; `adapters` and `screen`
//! implement them for real, and tests implement them with fakes. Add a trait
//! here only when code in this workspace uses it.
#![forbid(unsafe_code)]

use std::fmt;
use std::future::Future;
use std::os::fd::OwnedFd;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use domain::SessionId;
use domain::desktop::{Combo, Monitor, Rect, Shortcut, Window};
use domain::profiles::ProfileName;
use domain::workflows::WorkflowName;

/// A boxed future, so async methods can sit behind `dyn` traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Tells the time. Session lengths and timeouts read the time only through
/// this, so tests can control it.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

/// An image encoded as PNG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Png(pub Vec<u8>);

macro_rules! string_error {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct $name(pub String);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl std::error::Error for $name {}
    };
}

string_error!(
    /// Why a screen couldn't do what was asked, in words for a log or an agent.
    ScreenError
);

/// A program to start on a screen, and its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppCommand {
    /// A name to look up on `PATH`, or a path.
    pub program: String,
    pub args: Vec<String>,
    /// FORK PATCH: #4: validated extra environment variables for the app.
    pub env: Vec<(String, String)>,
}

/// What became of an app started on a screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launched {
    /// It opened a window, and the window is on the screen now.
    Window { pid: u32 },
    /// It is running, but opened no window in the time it was given.
    NoWindow { pid: u32, waited: Duration },
    /// It ended, and no window opened: it `failed`, or it ran and was done,
    /// like a launcher whose app opened nothing. `output` is the end of what
    /// it printed, which usually says why.
    Exited {
        status: String,
        failed: bool,
        output: String,
    },
    /// Its window was a password manager's or a password prompt's, which
    /// the screen never shows: the window was refused and the app ended.
    PasswordManager,
}

/// A point on a screen, in pixels from its top-left corner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub x: u32,
    pub y: u32,
}

/// A pointer button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

impl Button {
    pub const ALL: [Button; 3] = [Button::Left, Button::Middle, Button::Right];

    pub fn name(self) -> &'static str {
        match self {
            Button::Left => "left",
            Button::Middle => "middle",
            Button::Right => "right",
        }
    }

    pub fn from_name(name: &str) -> Option<Button> {
        Button::ALL.into_iter().find(|b| b.name() == name)
    }
}

/// What an agent does with its screen's own pointer and keyboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Moves the pointer to the point.
    Move(Point),
    /// Moves the pointer to `at`, then clicks `button` `count` times: two is
    /// a double click.
    Click {
        at: Point,
        button: Button,
        count: u32,
    },
    /// Types the text as key presses: `\n` is Enter, `\t` is Tab.
    Type(String),
    /// Presses a key combination, like `ctrl+shift+t`, and lets go of it.
    Key(String),
    /// Presses a key combination, holds it for `hold_ms` milliseconds, and
    /// lets go of it.
    KeyHold { combo: String, hold_ms: u32 },
    /// Moves the pointer to `at`, then turns the wheel `down` notches down
    /// and `right` notches right; negative is up or left.
    Scroll { at: Point, down: i32, right: i32 },
    /// Presses the left button at the first point, moves through every
    /// remaining point in order, and releases at the last. Always has at
    /// least two points.
    Drag(Vec<Point>),
    /// FORK PATCH: #3: Like [`Action::Drag`], but leaves the left button held
    /// at the last point.
    DragHold(Vec<Point>),
    /// FORK PATCH: #3: Moves the pointer to `at` and presses `button` without
    /// releasing it.
    MouseDown { at: Point, button: Button },
    /// FORK PATCH: #3: Moves the pointer to `at` (if given) and releases
    /// `button`.
    MouseUp { at: Option<Point>, button: Button },
}

/// A web page for the screen's browser to open.
#[derive(Clone, Debug)]
pub struct WebPage {
    /// An `http` or `https` URL with a host.
    pub url: String,
    /// In a private window, which has none of the session's cookies.
    pub private: bool,
    /// Open in a new tab in the same browser context instead of navigating
    /// the current tab.
    pub new_tab: bool,
    /// The saved profile the browser starts on, if it isn't running yet;
    /// `None`: a fresh one. The daemon fixes it per session.
    pub profile: Option<ProfileName>,
    /// The saved profile's lock, for the browser to inherit: the daemon's
    /// copy, given with `profile`.
    pub lock: Option<Arc<OwnedFd>>,
}

/// One open tab in the screen's browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserTab {
    /// 1-based stable tab id for this listing.
    pub id: usize,
    /// The tab's current page title.
    pub title: String,
    /// The tab's current URL (with embedded credentials and secret query
    /// parameters redacted).
    pub url: String,
    /// Whether this tab is currently active.
    pub active: bool,
    /// Whether this tab belongs to the browser's private (incognito) context.
    pub private: bool,
}

impl BrowserTab {
    /// Strips any embedded `userinfo@` from `url`'s authority and redacts
    /// values of sensitive query/fragment parameters so credentials and tokens
    /// are never echoed to agents or logs.
    pub fn redact_url(url: &str) -> String {
        let stripped = strip_userinfo(url);
        let (before_hash, fragment) = match stripped.split_once('#') {
            Some((head, frag)) => (head, Some(frag)),
            None => (stripped.as_str(), None),
        };
        let redacted_head = match before_hash.split_once('?') {
            Some((base, query)) => format!("{base}?{}", redact_kv_pairs(query)),
            None => before_hash.to_owned(),
        };
        match fragment {
            Some(frag) if frag.contains('=') => {
                format!("{redacted_head}#{}", redact_kv_pairs(frag))
            }
            Some(frag) => format!("{redacted_head}#{frag}"),
            None => redacted_head,
        }
    }
}

fn strip_userinfo(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let auth_end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(auth_end);
    match authority.rsplit_once('@') {
        Some((_, host_port)) => format!("{scheme}://{host_port}{suffix}"),
        None => url.to_owned(),
    }
}

fn redact_kv_pairs(pairs: &str) -> String {
    pairs
        .split('&')
        .map(|part| match part.split_once('=') {
            Some((key, _)) if is_sensitive_param(key) => format!("{key}=[REDACTED]"),
            _ => part.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn is_sensitive_param(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "token"
            | "access_token"
            | "id_token"
            | "refresh_token"
            | "auth"
            | "auth_token"
            | "authorization"
            | "api_key"
            | "apikey"
            | "key"
            | "secret"
            | "client_secret"
            | "password"
            | "passwd"
            | "pwd"
            | "pass"
            | "session"
            | "session_id"
            | "sessionid"
            | "sid"
            | "sig"
            | "signature"
            | "jwt"
            | "bearer"
            | "credential"
            | "credentials"
            | "private_key"
            | "x-amz-security-token"
            | "x-amz-signature"
            | "x-amz-credential"
    ) || lower.ends_with("_token")
        || lower.ends_with("_secret")
        || lower.ends_with("_password")
        || lower.ends_with("_api_key")
}

/// How to select an open browser tab for [`Screen::switch_tab`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabSelector {
    /// 1-based tab id from [`Screen::tabs`].
    Id(usize),
    /// Case-insensitive substring matching a tab's title or URL.
    Match(String),
}

/// A page the screen's browser opened, as it ended up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedPage {
    /// Where it ended up, after any redirects.
    pub url: String,
    pub title: String,
    /// Whether its `load` event fired; `false` if it was still loading when
    /// the browser stopped waiting.
    pub loaded: bool,
}

/// One interactive control on the agent's screen, from its accessibility tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Control {
    /// 1-based id from the latest `controls` listing.
    pub id: u32,
    /// Accessibility role name (e.g. `button`, `text`, `link`, `menu item`).
    pub role: String,
    /// Accessible name / label.
    pub name: String,
    /// Current text value for text/editable controls, never populated for secrets.
    pub value: Option<String>,
    /// Center point on screen in logical pixels, if the control reports bounds.
    pub center: Option<Point>,
    /// Notable states (e.g. `focused`, `checked`, `disabled`, `editable`).
    pub states: Vec<String>,
    /// Whether the control appears to be a password or secret input.
    pub secret: bool,
}

/// How to target an accessibility control for [`Screen::press_control`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlTarget {
    /// 1-based id from the last `controls` listing.
    Id(u32),
    /// Case-insensitive name (exact match preferred, then substring).
    Name(String),
}

/// What happened after pressing or filling an accessibility control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PressedControl {
    /// Short human-readable description for the agent.
    pub summary: String,
    /// Unambiguous accessible name of the activated control, when
    /// `press_control(name=...)` would uniquely resolve to it. Used by
    /// workflow recording to replace volatile `id`s with a durable name.
    pub canonical_name: Option<String>,
}

/// Search and pagination options for [`Screen::read_text_query`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadTextQuery {
    /// Case-insensitive substring filter over lines.
    pub find: Option<String>,
    /// Surrounding lines to include around each `find` match (`0..=10`).
    pub context: usize,
    /// Character offset into the text (`0` = start).
    pub offset: usize,
    /// Maximum characters to return.
    pub max_chars: usize,
}

impl ReadTextQuery {
    pub const DEFAULT_CONTEXT: usize = 2;
    pub const MAX_CONTEXT: usize = 10;
    pub const DEFAULT_MAX_CHARS: usize = 16_000;
    pub const MIN_MAX_CHARS: usize = 500;
    pub const MAX_MAX_CHARS: usize = 32_000;
}

impl Default for ReadTextQuery {
    fn default() -> Self {
        Self {
            find: None,
            context: Self::DEFAULT_CONTEXT,
            offset: 0,
            max_chars: Self::DEFAULT_MAX_CHARS,
        }
    }
}

/// Filters and/or paginates `full_text` according to `query`, safely on UTF-8
/// character boundaries.
///
/// - When `query.find` is non-empty, performs a case-insensitive substring
///   match over lines, returning matching lines plus up to `query.context`
///   surrounding lines on each side (merging overlapping or adjacent ranges
///   and separating disjoint ranges with `---`), or `No lines matching "..."`.
/// - Slices by `query.offset` and `query.max_chars` (counted in Unicode scalar
///   values), appending `[showing chars X..Y of Z; pass find or offset to read more]`
///   only when clipped.
/// - Preserves `full_text` verbatim when called with default options on text
///   that fits within `max_chars`.
pub fn apply_read_text_query(full_text: &str, query: &ReadTextQuery) -> String {
    let body = if let Some(needle) = query.find.as_deref().filter(|s| !s.trim().is_empty()) {
        let lines: Vec<&str> = full_text.lines().collect();
        let needle_lc = needle.to_lowercase();
        let context = query.context.min(ReadTextQuery::MAX_CONTEXT);
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            if line.to_lowercase().contains(&needle_lc) {
                let start = idx.saturating_sub(context);
                let end = idx
                    .saturating_add(context)
                    .saturating_add(1)
                    .min(lines.len());
                if let Some(last) = ranges.last_mut()
                    && start <= last.1
                {
                    last.1 = last.1.max(end);
                } else {
                    ranges.push((start, end));
                }
            }
        }
        if ranges.is_empty() {
            return format!("No lines matching {needle:?}.");
        }
        let mut out = String::new();
        for (block_idx, (start, end)) in ranges.into_iter().enumerate() {
            if block_idx > 0 {
                out.push_str("\n---\n");
            }
            if let Some(slice) = lines.get(start..end) {
                for (line_idx, line) in slice.iter().enumerate() {
                    if line_idx > 0 {
                        out.push('\n');
                    }
                    out.push_str(line);
                }
            }
        }
        out
    } else {
        full_text.to_owned()
    };

    slice_with_footer(&body, query.offset, query.max_chars)
}

fn slice_with_footer(text: &str, offset: usize, max_chars: usize) -> String {
    let mut total_chars = 0usize;
    let mut start_byte = None;
    let mut end_byte = None;
    let end_target = offset.saturating_add(max_chars);

    for (byte_idx, _) in text.char_indices() {
        if total_chars == offset {
            start_byte = Some(byte_idx);
        }
        if total_chars == end_target {
            end_byte = Some(byte_idx);
        }
        total_chars += 1;
    }

    let start = offset.min(total_chars);
    let end = end_target.min(total_chars);
    let start_byte = start_byte.unwrap_or(text.len());
    let end_byte = end_byte.unwrap_or(text.len());
    let slice = text.get(start_byte..end_byte).unwrap_or("");

    if start == 0 && end == total_chars {
        return slice.to_owned();
    }

    let footer = format!(
        "[showing chars {start}..{end} of {total_chars}; pass find or offset to read more]"
    );
    if slice.is_empty() {
        footer
    } else {
        format!("{slice}\n{footer}")
    }
}

/// State of a tracked browser download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadState {
    InProgress,
    Completed,
    Canceled,
}

impl DownloadState {
    pub fn word(self) -> &'static str {
        match self {
            DownloadState::InProgress => "in_progress",
            DownloadState::Completed => "completed",
            DownloadState::Canceled => "canceled",
        }
    }
}

/// One browser download tracked in this session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadInfo {
    /// Suggested filename from the server or URL.
    pub filename: String,
    /// Current download state.
    pub state: DownloadState,
    /// Bytes received so far (or final file size when completed).
    pub received_bytes: u64,
    /// Total expected bytes, if reported by the browser.
    pub total_bytes: Option<u64>,
    /// Readable local path on disk once completed.
    pub path: Option<String>,
    /// Redacted source URL (userinfo and query stripped), if available.
    pub url: Option<String>,
}

/// One open top-level window on the agent's screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    /// Stable monotonic window id assigned by the compositor (starts at 1).
    pub id: u64,
    /// The Wayland `xdg_toplevel` `app_id`, if the app set one.
    pub app_id: String,
    /// The program name used for app-limit checks (e.g. `"browser"` or `"foot"`),
    /// matching [`Screen::front_app`].
    pub app: Option<String>,
    /// The Wayland `xdg_toplevel` title, if the app set one.
    pub title: String,
    /// Whether this window is currently in front on the screen.
    pub front: bool,
}

/// A square 8-bit RGBA crop read directly from a screen's framebuffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CropPatch {
    pub left: u32,
    pub top: u32,
    pub rgba: Vec<u8>,
}

/// What [`Screen::wait_for`] waits for on the agent's screen.
///
/// At least one condition is set; when several are set, all must hold
/// simultaneously for the wait to match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaitCondition {
    /// Wait until visible accessibility text contains this substring (case-insensitive).
    pub text: Option<String>,
    /// Wait until visible accessibility text no longer contains this substring (case-insensitive).
    pub text_gone: Option<String>,
    /// Wait until an interactive accessibility control matches this name/value substring (case-insensitive).
    pub control: Option<String>,
    /// Wait until no interactive accessibility control matches this name/value substring (case-insensitive).
    pub control_gone: Option<String>,
    /// Wait until the active browser tab's URL contains this substring (case-insensitive).
    pub url_contains: Option<String>,
    /// Wait until the compositor draws a new frame or the front window changes.
    pub screen_change: bool,
    /// Maximum wait duration in milliseconds.
    pub timeout_ms: u32,
}

impl WaitCondition {
    /// Whether at least one condition is configured.
    pub fn has_condition(&self) -> bool {
        self.text.is_some()
            || self.text_gone.is_some()
            || self.control.is_some()
            || self.control_gone.is_some()
            || self.url_contains.is_some()
            || self.screen_change
    }
}

/// What happened when [`Screen::wait_for`] finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitOutcome {
    /// `true` if all requested conditions matched before `timeout_ms`; `false` on timeout.
    pub matched: bool,
    /// Elapsed wall-clock time in milliseconds.
    pub elapsed_ms: u64,
    /// Concise human-readable description of the condition(s) matched or waited for.
    pub detail: String,
}

/// An agent's screen, as its tools see it.
pub trait Screen: Send + Sync {
    /// The whole screen, as it is now.
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>>;
    /// Does `action` with the screen's pointer or keyboard, which nothing
    /// else drives, and returns once the app has drawn what it did in
    /// response, so the next screenshot shows it.
    fn act(&self, action: Action) -> BoxFuture<'_, Result<(), ScreenError>>;
    /// Like [`Screen::act`], but returns once the app has read the input
    /// without waiting for the screen to finish settling: used for
    /// intermediate steps of a `batch` before the final settle.
    fn act_fast(&self, action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        self.act(action)
    }
    /// Whether this screen's action methods (`act`, `press_control`,
    /// `open_page`, `launch`) already wait for the app and compositor to
    /// settle before returning. When `true`, `run_workflow` skips its
    /// redundant post-step PNG polling loop.
    fn settles_actions(&self) -> bool {
        false
    }
    /// Reads a `side`×`side` 8-bit RGBA patch centred on `(x, y)` (clamped
    /// inside the screen), returning `((left, top), rgba)`; `Ok(None)` falls
    /// back to cropping a full [`Screen::screenshot`].
    fn reference_crop(
        &self,
        x: u32,
        y: u32,
        side: u32,
    ) -> BoxFuture<'_, Result<Option<CropPatch>, ScreenError>> {
        let _ = (x, y, side);
        Box::pin(async { Ok(None) })
    }
    /// Starts an app on this screen and on no other, and waits a while for
    /// its window. The app ends with the screen, and so does all it starts.
    fn launch(&self, app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>>;
    /// Opens `page` in this screen's browser, starting the browser the
    /// first time, on `page.profile` or else a fresh profile, and returns
    /// once the page has loaded and is in front, so the next screenshot
    /// shows it. The browser ends with the screen; a fresh profile is
    /// deleted with it, a saved one is kept. A screen without a browser
    /// says so.
    fn open_page(&self, page: WebPage) -> BoxFuture<'_, Result<OpenedPage, ScreenError>> {
        let _ = page;
        Box::pin(async { Err(ScreenError("this screen has no browser".to_owned())) })
    }
    /// Lists the open tabs in this screen's browser in stable 1-based order.
    /// Returns an empty list when no browser is running or no tabs are open.
    fn tabs(&self) -> BoxFuture<'_, Result<Vec<BrowserTab>, ScreenError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// Switches to (or closes, when `close` is true) the browser tab matching
    /// `selector`, returning that tab's details.
    fn switch_tab(
        &self,
        selector: TabSelector,
        close: bool,
    ) -> BoxFuture<'_, Result<BrowserTab, ScreenError>> {
        let _ = (selector, close);
        Box::pin(async { Err(ScreenError("no browser is running".to_owned())) })
    }
    /// The app whose window is in front: the file name of the program
    /// [`Screen::launch`] started, if that process made the window, or
    /// `domain::limits::BROWSER` for the browser's; for a window any other
    /// process made (a child of one of those, say), the file name of the
    /// program that process runs. `None` with no window in front, or one
    /// whose process is gone.
    fn front_app(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }
    /// Lists open top-level windows on this screen, oldest first (with the
    /// front window marked `front: true`).
    fn windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, ScreenError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// Brings the open window with `id` to the front and gives it focus.
    fn focus_window(&self, id: u64) -> BoxFuture<'_, Result<(), ScreenError>> {
        let _ = id;
        Box::pin(async {
            Err(ScreenError(
                "this screen does not support switching windows".to_owned(),
            ))
        })
    }
    /// Lists interactive accessibility controls of the front window on this
    /// screen; `Ok(None)` when the front app exposes no accessibility tree.
    fn controls(
        &self,
        find: Option<String>,
        role: Option<String>,
    ) -> BoxFuture<'_, Result<Option<Vec<Control>>, ScreenError>> {
        let _ = (find, role);
        Box::pin(async { Ok(None) })
    }
    /// Like [`Screen::controls`], hinting that the caller will display at most
    /// `limit` matched controls (so coordinate resolution need not exceed it).
    fn controls_limited(
        &self,
        find: Option<String>,
        role: Option<String>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Option<Vec<Control>>, ScreenError>> {
        let _ = limit;
        self.controls(find, role)
    }
    /// Reads visible text of the front window via accessibility; `Ok(None)`
    /// when the front app exposes no accessibility tree.
    fn read_text(&self) -> BoxFuture<'_, Result<Option<String>, ScreenError>> {
        Box::pin(async { Ok(None) })
    }
    /// Reads visible text of the front window filtered and/or paginated by
    /// `query`; `Ok(None)` when the front app exposes no accessibility tree.
    fn read_text_query<'a>(
        &'a self,
        query: &'a ReadTextQuery,
    ) -> BoxFuture<'a, Result<Option<String>, ScreenError>> {
        Box::pin(async move {
            Ok(self
                .read_text()
                .await?
                .map(|text| apply_read_text_query(&text, query)))
        })
    }
    /// Reads UTF-8 text from this screen's isolated clipboard; `Ok(None)` when
    /// empty or when no plain-text selection is present. Never reads the
    /// user's desktop clipboard.
    fn read_clipboard(&self) -> BoxFuture<'_, Result<Option<String>, ScreenError>> {
        Box::pin(async { Ok(None) })
    }
    /// Sets UTF-8 text on this screen's isolated clipboard (empty string clears
    /// it). Never modifies the user's desktop clipboard.
    fn set_clipboard(&self, text: &str) -> BoxFuture<'_, Result<(), ScreenError>> {
        let _ = text;
        Box::pin(async {
            Err(ScreenError(
                "this screen does not support setting the clipboard".to_owned(),
            ))
        })
    }
    /// Presses or fills an accessibility control of the front window.
    fn press_control(
        &self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        let _ = (target, text, enter);
        Box::pin(async {
            Err(ScreenError(
                "this screen has no accessibility tree".to_owned(),
            ))
        })
    }
    /// Like [`Screen::press_control`], skipping post-action settle and
    /// navigation watches for intermediate non-submitting text fills in a
    /// `batch`.
    fn press_control_fast(
        &self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        self.press_control(target, text, enter)
    }
    /// Sets local file paths on a browser `<input type="file">` control.
    fn upload_files(
        &self,
        target: ControlTarget,
        files: Vec<String>,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        let _ = (target, files);
        Box::pin(async {
            Err(ScreenError(
                "this screen does not support direct file upload".to_owned(),
            ))
        })
    }
    /// Lists browser downloads tracked in this session, optionally waiting up
    /// to `wait` for any in-flight downloads to finish.
    fn downloads(&self, wait: Duration) -> BoxFuture<'_, Result<Vec<DownloadInfo>, ScreenError>> {
        let _ = wait;
        Box::pin(async { Ok(Vec::new()) })
    }
    /// Waits until `condition` holds on this screen, or until its timeout elapses.
    fn wait_for(
        &self,
        condition: WaitCondition,
    ) -> BoxFuture<'_, Result<WaitOutcome, ScreenError>> {
        let _ = condition;
        Box::pin(async {
            Err(ScreenError(
                "this screen does not support waiting for conditions".to_owned(),
            ))
        })
    }
    /// The guard is done with this screen for the tool call it was given
    /// for: `Some(why)` if the call was stopped on the way, and the agent
    /// gets `why` instead of the tool's result.
    fn end_call(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }
    /// FORK PATCH: #2: whether the call may give the user's own desktop its next
    /// input, asked before every one: `false` once the user stopped the call. A
    /// screen that can't say refuses.
    fn allow_input(&self) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }
    /// What the agent must be told besides the tool's result, once the call
    /// has ended: the user took over the screen while it waited.
    fn note(&self) -> Option<String> {
        None
    }
}

/// Asked before each input a tool call gives its screen: how a stop reaches
/// an input in progress (`domain::stop`).
pub trait InputGate: Send + Sync {
    /// Whether the next input may be given; `holds` if it leaves a button or
    /// key held down. `false`: give no more input, and release what is held.
    fn ask(&self, holds: bool) -> BoxFuture<'_, bool>;
    /// Everything the call held down is released.
    fn released(&self) -> BoxFuture<'_, ()>;
    /// Whether the call was stopped while it waits for the app between
    /// inputs: it stops waiting, and asks no more.
    fn stopped(&self) -> bool {
        false
    }
}

/// What the user did in a screen's live view, as taking it over cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserInput {
    /// A pointer button pressed.
    Click,
    /// A key pressed.
    Key { escape: bool },
    /// Anything else: motion, a release, scroll.
    Other,
    /// The live view window closed or disconnected (not a user input to
    /// forward or drop; notifies the daemon so a future tool call can reopen
    /// the view).
    ViewClosed,
}

/// What a screen's live view is told by the daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewNotice {
    /// Give the user's oldest input not yet decided to the screen.
    Forward,
    /// Drop it.
    Drop,
    /// The user has the screen: show the banner.
    TakenOver,
    /// The screen is handed back: banner off, the user's held buttons and
    /// keys released.
    Given,
}

/// An agent's screen, as the daemon runs it: the steps of
/// `domain::lifecycle` that touch the world.
pub trait ScreenProcess: Screen {
    /// The process id, for the log.
    fn pid(&self) -> u32;
    /// Resolves once the screen says it is up (`Event::ScreenStarted`), or
    /// fails if it doesn't in time.
    fn started(&self) -> BoxFuture<'_, Result<(), ScreenError>>;
    /// The readiness check (`Effect::VerifyScreen`): passes only if the
    /// screen really serves what the agent will ask of it.
    fn verify(&self) -> BoxFuture<'_, Result<(), ScreenError>>;
    /// Opens the screen's live view, a window called `title` on the user's
    /// desktop. It closes when the screen does.
    fn open_view(&self, title: String) -> BoxFuture<'_, Result<(), ScreenError>>;
    /// Closes the screen's live view window on the user's desktop without
    /// ending the screen or session. No-op when no view is open.
    fn close_view(&self) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }
    /// The next input the user gave in the live view, in order; `None` once
    /// the screen can report no more. Each must be answered with
    /// `ViewNotice::Forward` or `ViewNotice::Drop`, in order.
    fn user_input(&self) -> BoxFuture<'_, Option<UserInput>> {
        Box::pin(async { None })
    }
    /// Tells the live view `notice`, after every notice told before it.
    fn tell_view(&self, _notice: ViewNotice) {}
    /// Resolves when the process has exited, for whatever reason.
    fn exited(&self) -> BoxFuture<'_, ()>;
    /// `Screen::act`, asking `gate` before each input. Refused, it releases
    /// what the action holds down and fails.
    fn act_gated<'a>(
        &'a self,
        action: Action,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<(), ScreenError>>;
    /// `Screen::act_fast`, asking `gate` before each input.
    fn act_fast_gated<'a>(
        &'a self,
        action: Action,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<(), ScreenError>> {
        self.act_gated(action, gate)
    }
    /// `Screen::open_page`, which opens nothing once `gate` says the call was
    /// stopped, even if the browser is still starting then.
    fn open_page_gated(
        &self,
        page: WebPage,
        gate: Arc<dyn InputGate>,
    ) -> BoxFuture<'_, Result<OpenedPage, ScreenError>>;
    /// `Screen::switch_tab`, stopping promptly when `gate` says the call was
    /// stopped.
    fn switch_tab_gated(
        &self,
        selector: TabSelector,
        close: bool,
        gate: Arc<dyn InputGate>,
    ) -> BoxFuture<'_, Result<BrowserTab, ScreenError>> {
        let _ = gate;
        self.switch_tab(selector, close)
    }
    /// `Screen::press_control`, asking `gate` before any injected input so a
    /// stop interrupts mid-flight fills or clicks.
    fn press_control_gated<'a>(
        &'a self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<PressedControl, ScreenError>> {
        let _ = gate;
        self.press_control(target, text, enter)
    }
    /// `Screen::press_control_fast`, asking `gate` before any injected input so
    /// a stop interrupts mid-flight fills or clicks.
    fn press_control_fast_gated<'a>(
        &'a self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<PressedControl, ScreenError>> {
        self.press_control_gated(target, text, enter, gate)
    }
    /// `Screen::upload_files`, asking `gate` before mutating the file input.
    fn upload_files_gated<'a>(
        &'a self,
        target: ControlTarget,
        files: Vec<String>,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<PressedControl, ScreenError>> {
        let _ = gate;
        self.upload_files(target, files)
    }
    /// `Screen::downloads`, stopping any wait promptly once `gate` says the
    /// call was stopped.
    fn downloads_gated<'a>(
        &'a self,
        wait: Duration,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<Vec<DownloadInfo>, ScreenError>> {
        let _ = gate;
        self.downloads(wait)
    }
    /// `Screen::wait_for`, checking `gate` on every tick so a user stop
    /// cancels the wait immediately.
    fn wait_for_gated<'a>(
        &'a self,
        condition: WaitCondition,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<WaitOutcome, ScreenError>> {
        let _ = gate;
        self.wait_for(condition)
    }
    /// `Screen::focus_window`, stopping promptly if `gate` says the call was
    /// stopped while waiting for the newly focused app to process focus.
    fn focus_window_gated<'a>(
        &'a self,
        id: u64,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<(), ScreenError>> {
        let _ = gate;
        self.focus_window(id)
    }
    /// `Effect::Teardown`: kills the screen and everything it started, waits
    /// until they are gone, and removes the files they leave. Needs nothing
    /// from the screen itself.
    fn teardown(&self) -> BoxFuture<'_, ()>;
    /// FORK PATCH: #3: releases any pointer buttons the agent left held down
    /// between tool calls.
    fn release_buttons(&self) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }
}

string_error!(
    /// Why the user's desktop couldn't do what was asked, in words for the user.
    DesktopError
);

/// The user's desktop, as the live views need it: the one place that knows
/// which desktop it is. Hyprland first; other desktops implement this later.
pub trait Desktop: Send + Sync {
    /// Makes every window with app id `domain::view::APP_ID` open on the
    /// views' workspace without taking the user there or taking their
    /// focus. Asked before every view opens, so it must be safe to repeat.
    fn place_views(&self) -> BoxFuture<'_, Result<(), DesktopError>>;
    /// Takes the user to the views. Returns where they are, in words for
    /// the user, such as "workspace 10".
    fn show_views(&self) -> BoxFuture<'_, Result<String, DesktopError>>;
    /// Takes the user to the views and focuses the live view titled `title`,
    /// when the desktop can find it (otherwise behaves like [`Desktop::show_views`]).
    fn focus_view(&self, title: &str) -> BoxFuture<'_, Result<String, DesktopError>> {
        let _ = title;
        self.show_views()
    }
    /// Shows `message` in the desktop's own notice, which goes away by
    /// itself: for when the notification service can't show one.
    fn notify(&self, message: String) -> BoxFuture<'_, Result<(), DesktopError>>;
}

/// FORK PATCH: #2: input for the user's own pointer and keyboard, given where
/// the pointer is and to the window that has the keyboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopInput {
    Click {
        button: Button,
        count: u32,
    },
    /// Wheel notches down and right; negative is up or left.
    Scroll {
        down: i32,
        right: i32,
    },
    Type(String),
    Key(Combo),
}

/// FORK PATCH: #2: the user's real desktop, as the desktop tools use it.
pub trait UserDesktop: Send + Sync + std::fmt::Debug {
    fn windows(&self) -> BoxFuture<'_, Result<Vec<Window>, DesktopError>>;
    fn monitors(&self) -> BoxFuture<'_, Result<Vec<Monitor>, DesktopError>>;
    /// The address of the window that has the keyboard, if one has.
    fn active_window(&self) -> BoxFuture<'_, Result<Option<String>, DesktopError>>;
    /// Whether the session is locked.
    fn locked(&self) -> BoxFuture<'_, Result<bool, DesktopError>>;
    /// The shortcuts the desktop binds for itself.
    fn shortcuts(&self) -> BoxFuture<'_, Result<Vec<Shortcut>, DesktopError>>;
    /// Gives the window at `address` the keyboard, showing its workspace.
    fn focus(&self, address: String) -> BoxFuture<'_, Result<(), DesktopError>>;
    /// Moves the user's pointer to the point of the desktop.
    fn move_pointer(&self, x: i32, y: i32) -> BoxFuture<'_, Result<(), DesktopError>>;
    /// Where the user's pointer is.
    fn pointer(&self) -> BoxFuture<'_, Result<(i32, i32), DesktopError>>;
    /// `region` of what the desktop shows, at `scale` pixels per logical pixel.
    fn capture(&self, region: Rect, scale: f64) -> BoxFuture<'_, Result<Png, DesktopError>>;
    fn input(&self, input: DesktopInput) -> BoxFuture<'_, Result<(), DesktopError>>;
}

/// Starts screens: one per session.
pub trait Screens: Send + Sync {
    /// `Effect::SpawnScreen`. Returns as soon as the process exists, so a
    /// teardown can stop it while it is still starting.
    fn spawn(&self, session: SessionId) -> Result<Arc<dyn ScreenProcess>, ScreenError>;
}

/// A desktop notification, for the notification service to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub summary: String,
    pub body: String,
    /// Its buttons, as (key, label).
    pub actions: Vec<(String, String)>,
    /// How long it stays, in milliseconds; `None`: until the user answers it.
    pub expires_ms: Option<u32>,
    /// The notification it takes the place of.
    pub replaces: Option<u32>,
}

/// What became of an agent's request for the user to take over its screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeOverOutcome {
    /// The user took over the screen and handed control back.
    HandedBack,
    /// The user clicked Cancel to decline the takeover request.
    Declined,
    /// The user didn't take over before the timeout elapsed.
    TimedOut,
    /// The user stopped the agent while waiting.
    Stopped,
}

/// What the notification service did, in the order it did it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// It showed the session's notification, with this id.
    Shown(SessionId, u32),
    /// It didn't, and why: no session bus, no service on it, or an error.
    Failed(SessionId, String),
    /// It showed the takeover-request notification `(session, request)` with this id.
    TakeOverShown(SessionId, u64, u32),
    /// Showing the takeover-request notification `(session, request)` failed.
    TakeOverFailed(SessionId, u64, String),
    /// The user pressed the button with this key on notification `id`,
    /// whichever app's it is.
    Action(u32, String),
    /// Notification `id` was closed, whichever app's it is.
    Closed(u32),
    /// The service went away, and every notification it showed with it: a
    /// new one starts its ids again.
    Gone,
}

/// The desktop's notification service. Nothing here waits for it: what it
/// does comes back from [`Notifications::heard`], in the order it did it.
pub trait Notifications: Send + Sync {
    /// Asks the service to show the session's notification. Its answer,
    /// whenever it comes, is heard as `Shown` or `Failed`.
    fn show(&self, session: SessionId, notification: Notification);
    /// Asks the service to show a takeover-request notification for `session`
    /// (keyed by monotonic `request`). Its answer is heard as
    /// `Heard::TakeOverShown` or `Heard::TakeOverFailed`.
    fn show_takeover(&self, session: SessionId, request: u64, notification: Notification) {
        let _ = (session, request);
        self.send(notification);
    }
    /// Shows `notification`, needing no answer.
    fn send(&self, notification: Notification);
    /// Resolves once everything asked for so far has been sent.
    fn flush(&self) -> BoxFuture<'_, ()>;
    /// The next thing heard from the service. One task at a time asks.
    fn heard(&self) -> BoxFuture<'_, Heard>;
}

string_error!(
    /// Why the workflow store failed, in words for the agent.
    WorkflowStoreError
);

/// The saved workflows: each a folder of files, by name.
pub trait Workflows: Send + Sync {
    /// Every workflow's name, sorted (byte order).
    fn names(&self) -> Result<Vec<WorkflowName>, WorkflowStoreError>;
    /// File `file` of workflow `name`; `None` if either is missing.
    fn read(&self, name: &WorkflowName, file: &str) -> Result<Option<Vec<u8>>, WorkflowStoreError>;
    /// Makes workflow `name` exactly these files (name, bytes), replacing
    /// all of it if it exists. Says whether it did exist.
    fn save(
        &self,
        name: &WorkflowName,
        files: Vec<(String, Vec<u8>)>,
    ) -> Result<bool, WorkflowStoreError>;
    /// Deletes workflow `name` and every file in it. Says whether it existed.
    fn forget(&self, name: &WorkflowName) -> Result<bool, WorkflowStoreError>;
}
