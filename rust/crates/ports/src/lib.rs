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
    /// The saved profile the browser starts on, if it isn't running yet;
    /// `None`: a fresh one. The daemon fixes it per session.
    pub profile: Option<ProfileName>,
    /// The saved profile's lock, for the browser to inherit: the daemon's
    /// copy, given with `profile`.
    pub lock: Option<Arc<OwnedFd>>,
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
}

/// A square 8-bit RGBA crop read directly from a screen's framebuffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CropPatch {
    pub left: u32,
    pub top: u32,
    pub rgba: Vec<u8>,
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
    /// The app whose window is in front: the file name of the program
    /// [`Screen::launch`] started, if that process made the window, or
    /// `domain::limits::BROWSER` for the browser's; for a window any other
    /// process made (a child of one of those, say), the file name of the
    /// program that process runs. `None` with no window in front, or one
    /// whose process is gone.
    fn front_app(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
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
    /// Reads visible text of the front window via accessibility; `Ok(None)`
    /// when the front app exposes no accessibility tree.
    fn read_text(&self) -> BoxFuture<'_, Result<Option<String>, ScreenError>> {
        Box::pin(async { Ok(None) })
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

/// What the notification service did, in the order it did it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// It showed the session's notification, with this id.
    Shown(SessionId, u32),
    /// It didn't, and why: no session bus, no service on it, or an error.
    Failed(SessionId, String),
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
