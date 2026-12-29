//! What the daemon and a screen process say to each other.
//!
//! The daemon starts the screen with the path of the Wayland socket to make,
//! then, if there is one, the path of the user's desktop's Wayland socket,
//! where the screen's live view opens; and pipes for its stdin and stdout:
//!
//! - The screen writes [`READY`] on a line once apps can connect to it.
//! - Then the daemon writes one [`Request`] per line, and reads one reply per
//!   request: a [`Reply`] line, followed for `png <n>` and `json <n>` by that
//!   many bytes.
//! - The screen exits when its stdin closes, so it never outlives the daemon.
//!
//! Pipes, not a socket: nothing but the daemon can reach the screen this way,
//! and there is no file to clean up.
//!
//! With a desktop, the screen also listens on [`USER_SOCKET`], next to its
//! Wayland socket, before it says [`READY`]. The daemon connects once, and
//! the screen then stops listening and removes the file, before any app can
//! start. On it the screen reports the user's input in the live view, one
//! [`UserInput`] line each, and the daemon writes [`ViewNotice`] lines: one
//! `forward` or `drop` per input, in order, and `taken` and `given`.

use ports::{UserInput, ViewNotice};

use std::time::Duration;

use ports::{Action, Button, Point};

/// The file name of the socket for the user's input, in the Wayland
/// socket's directory.
pub const USER_SOCKET: &str = "user";

/// A [`UserInput`] as a line.
pub fn input_line(input: UserInput) -> &'static str {
    match input {
        UserInput::Click => "click\n",
        UserInput::Key { escape: true } => "key escape\n",
        UserInput::Key { escape: false } => "key other\n",
        UserInput::Other => "other\n",
        UserInput::ViewClosed => "view-closed\n",
    }
}

/// A line as read, without its newline.
pub fn parse_input(line: &str) -> Option<UserInput> {
    match line {
        "click" => Some(UserInput::Click),
        "key escape" => Some(UserInput::Key { escape: true }),
        "key other" => Some(UserInput::Key { escape: false }),
        "other" => Some(UserInput::Other),
        "view-closed" => Some(UserInput::ViewClosed),
        _ => None,
    }
}

/// A [`ViewNotice`] as a line.
pub fn notice_line(notice: ViewNotice) -> &'static str {
    match notice {
        ViewNotice::Forward => "forward\n",
        ViewNotice::Drop => "drop\n",
        ViewNotice::TakenOver => "taken\n",
        ViewNotice::Given => "given\n",
    }
}

/// A line as read, without its newline.
pub fn parse_notice(line: &str) -> Option<ViewNotice> {
    match line {
        "forward" => Some(ViewNotice::Forward),
        "drop" => Some(ViewNotice::Drop),
        "taken" => Some(ViewNotice::TakenOver),
        "given" => Some(ViewNotice::Given),
        _ => None,
    }
}

/// The screen's first line.
pub const READY: &str = "ready";

/// A request from the daemon, one per line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// The whole screen, as a PNG.
    Screenshot,
    /// The screen's [`Status`].
    Status,
    /// Do this with the pointer or keyboard; answered with [`Reply::Done`].
    Act(Action),
    /// Move there and press the left button, or release it: a drag's ends,
    /// sent apart so the app can start a drag in between. Answered with
    /// [`Reply::Done`].
    Press(Point),
    /// A chunk of pointer motion waypoints during a drag, sent in one request
    /// and answered with [`Reply::Done`].
    Moves(Vec<Point>),
    Release(Point),
    /// Press and hold a key combination without releasing it yet; answered
    /// with [`Reply::Done`].
    KeyDown(String),
    /// Release a key combination held by [`Request::KeyDown`]; answered with
    /// [`Reply::Done`].
    KeyUp(String),
    /// A `side`×`side` 8-bit RGBA crop at `(left, top)`, answered with
    /// [`Reply::Raw`].
    Crop {
        left: u32,
        top: u32,
        side: u32,
    },
    /// The apps' windows, oldest first (one an app brought back to the front
    /// counts as new), as a JSON array of
    /// `{"id": .., "app_id": .., "title": .., "front": .., "pid": ..}`.
    Windows,
    /// Brings the window with this id to the front and gives it focus.
    /// Answered with [`Reply::Done`], or [`Reply::Error`] if no open window
    /// has that id.
    FocusWindow(u64),
    /// Open the live view, a window with this title on the user's desktop.
    /// Answered with [`Reply::Done`]; opening it again changes nothing.
    View(String),
    /// Close the live view window on the user's desktop without ending the
    /// screen. Answered with [`Reply::Done`]; closing a closed view changes
    /// nothing.
    CloseView,
    /// FORK PATCH: #3: release any pointer buttons the agent left held down.
    ReleaseButtons,
    /// Read plain UTF-8 text from this screen's isolated clipboard (never the
    /// user's desktop clipboard), answered with [`Reply::Json`]
    /// `{"text": string | null}`.
    GetClipboard,
    /// Set plain UTF-8 text on this screen's isolated clipboard (empty clears
    /// it; never bridges to the user's desktop clipboard), answered with
    /// [`Reply::Done`].
    SetClipboard(String),
}

impl Request {
    pub fn line(&self) -> String {
        match self {
            Request::Screenshot => "screenshot\n".to_owned(),
            Request::Status => "status\n".to_owned(),
            Request::Act(Action::Move(to)) => format!("move {} {}\n", to.x, to.y),
            Request::Act(Action::Click { at, button, count }) => {
                format!("click {} {} {} {count}\n", at.x, at.y, button.name())
            }
            Request::Act(Action::Type(text)) => format!("type {}\n", escape(text)),
            Request::Act(Action::Key(combo)) => format!("key {}\n", escape(combo)),
            Request::Act(Action::KeyHold { combo, hold_ms }) => {
                format!("keyhold {hold_ms} {}\n", escape(combo))
            }
            Request::Act(Action::Scroll { at, down, right }) => {
                format!("scroll {} {} {down} {right}\n", at.x, at.y)
            }
            Request::Act(Action::Drag(points)) => {
                let mut line = String::from("drag");
                for p in points {
                    line.push_str(&format!(" {} {}", p.x, p.y));
                }
                line.push('\n');
                line
            }
            Request::Act(Action::DragHold(points)) => {
                let mut line = String::from("draghold");
                for p in points {
                    line.push_str(&format!(" {} {}", p.x, p.y));
                }
                line.push('\n');
                line
            }
            Request::Act(Action::MouseDown { at, button }) => {
                format!("mousedown {} {} {}\n", at.x, at.y, button.name())
            }
            Request::Act(Action::MouseUp {
                at: Some(at),
                button,
            }) => {
                format!("mouseup {} {} {}\n", at.x, at.y, button.name())
            }
            Request::Act(Action::MouseUp { at: None, button }) => {
                format!("mouseup {}\n", button.name())
            }
            Request::Press(at) => format!("press {} {}\n", at.x, at.y),
            Request::Moves(points) => {
                let mut line = String::from("moves");
                for p in points {
                    line.push_str(&format!(" {} {}", p.x, p.y));
                }
                line.push('\n');
                line
            }
            Request::Release(at) => format!("release {} {}\n", at.x, at.y),
            Request::KeyDown(combo) => format!("keydown {}\n", escape(combo)),
            Request::KeyUp(combo) => format!("keyup {}\n", escape(combo)),
            Request::Crop { left, top, side } => format!("crop {left} {top} {side}\n"),
            Request::Windows => "windows\n".to_owned(),
            Request::FocusWindow(id) => format!("focus-window {id}\n"),
            Request::View(title) => format!("view {}\n", escape(title)),
            Request::CloseView => "close-view\n".to_owned(),
            Request::ReleaseButtons => "release-buttons\n".to_owned(),
            Request::GetClipboard => "get-clipboard\n".to_owned(),
            Request::SetClipboard(text) => format!("set-clipboard {}\n", escape(text)),
        }
    }

    /// A line as read, without its newline.
    pub fn parse(line: &str) -> Option<Self> {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        match (word, rest) {
            ("screenshot", "") => Some(Request::Screenshot),
            ("status", "") => Some(Request::Status),
            ("move", _) => {
                let [x, y] = words(rest)?;
                Some(Request::Act(Action::Move(point(x, y)?)))
            }
            ("click", _) => {
                let [x, y, button, count] = words(rest)?;
                Some(Request::Act(Action::Click {
                    at: point(x, y)?,
                    button: Button::from_name(button)?,
                    count: count.parse().ok()?,
                }))
            }
            ("type", _) => unescape(rest).map(|text| Request::Act(Action::Type(text))),
            ("key", _) => unescape(rest).map(|combo| Request::Act(Action::Key(combo))),
            ("keyhold", _) => {
                let (ms, combo) = rest.split_once(' ')?;
                Some(Request::Act(Action::KeyHold {
                    combo: unescape(combo)?,
                    hold_ms: ms.parse().ok()?,
                }))
            }
            ("scroll", _) => {
                let [x, y, down, right] = words(rest)?;
                Some(Request::Act(Action::Scroll {
                    at: point(x, y)?,
                    down: down.parse().ok()?,
                    right: right.parse().ok()?,
                }))
            }
            ("press", _) => {
                let [x, y] = words(rest)?;
                Some(Request::Press(point(x, y)?))
            }
            ("moves", _) => {
                let pts = parse_points(rest, 1)?;
                Some(Request::Moves(pts))
            }
            ("release", _) => {
                let [x, y] = words(rest)?;
                Some(Request::Release(point(x, y)?))
            }
            ("keydown", _) => unescape(rest).map(Request::KeyDown),
            ("keyup", _) => unescape(rest).map(Request::KeyUp),
            ("crop", _) => {
                let [left, top, side] = words(rest)?;
                let side: u32 = side.parse().ok()?;
                (side > 0).then_some(Request::Crop {
                    left: left.parse().ok()?,
                    top: top.parse().ok()?,
                    side,
                })
            }
            ("drag", _) => {
                let pts = parse_points(rest, 2)?;
                Some(Request::Act(Action::Drag(pts)))
            }
            ("draghold", _) => {
                let pts = parse_points(rest, 2)?;
                Some(Request::Act(Action::DragHold(pts)))
            }
            ("mousedown", _) => {
                let [x, y, button] = words(rest)?;
                Some(Request::Act(Action::MouseDown {
                    at: point(x, y)?,
                    button: Button::from_name(button)?,
                }))
            }
            ("mouseup", _) => {
                let parts: Vec<&str> = rest.split(' ').collect();
                match parts.as_slice() {
                    [button] => Some(Request::Act(Action::MouseUp {
                        at: None,
                        button: Button::from_name(button)?,
                    })),
                    [x, y, button] => Some(Request::Act(Action::MouseUp {
                        at: Some(point(x, y)?),
                        button: Button::from_name(button)?,
                    })),
                    _ => None,
                }
            }
            ("windows", "") => Some(Request::Windows),
            ("focus-window", _) => rest.parse().ok().map(Request::FocusWindow),
            ("view", _) => unescape(rest).map(Request::View),
            ("close-view", "") => Some(Request::CloseView),
            ("release-buttons", "") => Some(Request::ReleaseButtons),
            ("get-clipboard", "") => Some(Request::GetClipboard),
            ("set-clipboard", _) => unescape(rest).map(Request::SetClipboard),
            _ => None,
        }
    }
}

/// `text` on one line: backslash, newline and carriage return escaped.
fn escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn unescape(line: &str) -> Option<String> {
    let mut text = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        text.push(match c {
            '\\' => match chars.next()? {
                '\\' => '\\',
                'n' => '\n',
                'r' => '\r',
                _ => return None,
            },
            c => c,
        });
    }
    Some(text)
}

/// Exactly `N` words, without heap allocation.
fn words<const N: usize>(text: &str) -> Option<[&str; N]> {
    let mut parts = text.split(' ');
    let mut out = [""; N];
    for slot in &mut out {
        *slot = parts.next()?;
    }
    parts.next().is_none().then_some(out)
}

fn point(x: &str, y: &str) -> Option<Point> {
    Some(Point {
        x: x.parse().ok()?,
        y: y.parse().ok()?,
    })
}

/// Maximum coordinate pairs accepted in one `moves` or `drag` protocol line.
const MAX_PROTO_POINTS: usize = 1024;

fn parse_points(rest: &str, min: usize) -> Option<Vec<Point>> {
    if rest.is_empty() {
        return None;
    }
    let mut parts = rest.split(' ');
    let mut pts = Vec::new();
    while let Some(x) = parts.next() {
        if pts.len() >= MAX_PROTO_POINTS {
            return None;
        }
        let y = parts.next()?;
        pts.push(point(x, y)?);
    }
    (pts.len() >= min).then_some(pts)
}

/// What has happened on a screen so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// How many app windows have drawn their first picture.
    pub windows: u64,
    /// How many times apps have drawn (committed a surface).
    pub commits: u64,
    /// How long since an app last drew.
    pub idle: Duration,
    /// Whether the app on the screen may not have read all the input yet.
    pub unread: bool,
    /// The process id of the app whose window is in front, if there is one.
    pub front: Option<u32>,
    /// How many windows were refused as password managers' or password
    /// prompts', and their apps ended.
    pub refused: u64,
    /// What the screen renders with.
    pub renderer: Renderer,
    /// How many commits gave a surface a GPU buffer (linux-dmabuf).
    pub dmabuf_commits: u64,
}

/// What a screen renders with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Renderer {
    /// OpenGL ES, on the GPU.
    Gles,
    /// Pixman, in software.
    Pixman,
}

impl Renderer {
    pub fn name(self) -> &'static str {
        match self {
            Renderer::Gles => "gles",
            Renderer::Pixman => "pixman",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "gles" => Some(Renderer::Gles),
            "pixman" => Some(Renderer::Pixman),
            _ => None,
        }
    }
}

/// The line that starts a reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// A PNG of this many bytes follows.
    Png(usize),
    /// Raw RGBA bytes of this length follow.
    Raw(usize),
    Status(Status),
    /// The action is done: the app has the input. The number is
    /// [`Status::commits`] at that moment, to tell when the app has drawn its
    /// response.
    Done(u64),
    /// JSON of this many bytes follows.
    Json(usize),
    /// The request failed, and why. Nothing follows.
    Error(String),
}

impl Reply {
    pub fn line(&self) -> String {
        match self {
            Reply::Png(len) => format!("png {len}\n"),
            Reply::Raw(len) => format!("raw {len}\n"),
            Reply::Status(Status {
                windows,
                commits,
                idle,
                unread,
                front,
                refused,
                renderer,
                dmabuf_commits,
            }) => format!(
                "status {windows} {commits} {} {} {} {refused} {} {dmabuf_commits}\n",
                idle.as_millis(),
                u8::from(*unread),
                front.unwrap_or(0),
                renderer.name()
            ),
            Reply::Done(commits) => format!("done {commits}\n"),
            Reply::Json(len) => format!("json {len}\n"),
            Reply::Error(why) => format!("error {}\n", why.replace('\n', " ")),
        }
    }

    pub fn parse(line: &str) -> Option<Self> {
        let line = line.trim_end();
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        match word {
            "png" => rest.parse().ok().map(Reply::Png),
            "raw" => rest.parse().ok().map(Reply::Raw),
            "status" => {
                let [
                    windows,
                    commits,
                    idle,
                    unread,
                    front,
                    refused,
                    renderer,
                    dmabuf_commits,
                ] = words(rest)?;
                Some(Reply::Status(Status {
                    windows: windows.parse().ok()?,
                    commits: commits.parse().ok()?,
                    idle: Duration::from_millis(idle.parse().ok()?),
                    unread: unread == "1",
                    front: Some(front.parse().ok()?).filter(|pid| *pid != 0),
                    refused: refused.parse().ok()?,
                    renderer: Renderer::parse(renderer)?,
                    dmabuf_commits: dmabuf_commits.parse().ok()?,
                }))
            }
            "done" => rest.parse().ok().map(Reply::Done),
            "json" => rest.parse().ok().map(Reply::Json),
            "error" => Some(Reply::Error(rest.to_owned())),
            _ => None,
        }
    }
}
