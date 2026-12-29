//! The daemon's side of a screen: starting the process, asking it for
//! pixels, and tearing it down.

use std::fs;
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use domain::SessionId;
use ports::{
    Action, AppCommand, BoxFuture, BrowserTab, Control, ControlTarget, CropPatch, DownloadInfo,
    InputGate, Launched, OpenedPage, Png, PressedControl, ReadTextQuery, Screen, ScreenError,
    ScreenProcess, Screens, TabSelector, UserInput, ViewNotice, WaitCondition, WaitOutcome,
    WebPage, WindowInfo,
};
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, Notify, OnceCell, watch};
use tokio::time::timeout;
use tracing::warn;

use crate::SIZE;
use crate::a11y::A11yCache;
use crate::apps::Apps;
use crate::browser::{Browser, TrackedDownload};
use crate::bus::ScreenBus;
use crate::protocol::{READY, Reply, Request, Status, USER_SOCKET};
use crate::settle::parts;
use crate::user::UserLink;

/// How long a screen may take to say it is up.
const START_TIME: Duration = Duration::from_secs(10);
/// How long a screen may take to answer a request.
const ANSWER_TIME: Duration = Duration::from_secs(10);
/// The largest reply read from a screen; a screenshot is far smaller.
const MAX_REPLY: usize = 64 << 20;
/// The Wayland socket's file name, in the screen's own directory.
const SOCKET: &str = "wayland";
/// How often a paced wait (such as `key` `hold_ms`) checks `gate.stopped()`
/// so a user stop or takeover releases held inputs promptly.
const HOLD_STOP_POLL: Duration = Duration::from_millis(10);

/// Starts screens as `hypr-computer-screen` processes, each with its files in
/// a directory of its own, `<dir>/screen-<session number>/`, and its live
/// view on the user's desktop, the Wayland socket `desktop`, if there is one.
/// Their browser is `browser`, or else the first Chromium-family browser on
/// `PATH`; the saved profiles it may start on are in `profiles`.
#[derive(Debug)]
pub struct ScreenProcesses {
    program: PathBuf,
    dir: PathBuf,
    desktop: Option<PathBuf>,
    browser: Option<PathBuf>,
    proxy: SocketAddr,
    profiles: Option<PathBuf>,
    downloads: Option<(PathBuf, String)>,
}

impl ScreenProcesses {
    pub fn new(
        program: PathBuf,
        dir: PathBuf,
        desktop: Option<PathBuf>,
        browser: Option<PathBuf>,
        proxy: SocketAddr,
        profiles: Option<PathBuf>,
    ) -> Self {
        Self {
            program,
            dir,
            desktop,
            browser,
            proxy,
            profiles,
            downloads: None,
        }
    }

    /// Configures the persistent downloads root and daemon run identifier so
    /// each session gets a private persistent folder `<root>/<run>.session-<n>`
    /// that survives session teardown and is swept alongside log retention.
    pub fn with_downloads(mut self, root: PathBuf, run: String) -> Self {
        self.downloads = Some((root, run));
        self
    }
}

impl Screens for ScreenProcesses {
    fn spawn(&self, session: SessionId) -> Result<Arc<dyn ScreenProcess>, ScreenError> {
        let dir = self.dir.join(format!("screen-{}", session.get()));
        fresh_private_dir(&dir)
            .map_err(|e| ScreenError(format!("can't create {}: {e}", dir.display())))?;
        let failed = |why: String| {
            let _ = fs::remove_dir_all(&dir);
            ScreenError(why)
        };
        let mut child = Command::new(&self.program)
            .arg(dir.join(SOCKET))
            .args(&self.desktop)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // A group of its own, so a teardown kills it and all it starts.
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| failed(format!("can't start {}: {e}", self.program.display())))?;
        let (Some(pid), Some(stdin), Some(stdout)) =
            (child.id(), child.stdin.take(), child.stdout.take())
        else {
            return Err(failed(
                "the screen process vanished as it started".to_owned(),
            ));
        };
        let group = i32::try_from(pid)
            .ok()
            .and_then(Pid::from_raw)
            .ok_or_else(|| failed(format!("the screen got an impossible pid, {pid}")))?;

        let (gone, exited) = watch::channel(false);
        let (ending, _) = watch::channel(false);
        tokio::spawn(async move {
            let _ = child.wait().await;
            gone.send_replace(true);
        });
        let downloads_dir = match &self.downloads {
            Some((root, run)) => root.join(format!("{run}.session-{}", session.get())),
            None => dir.join("downloads"),
        };
        Ok(Arc::new(ScreenChild {
            pid,
            group,
            dir,
            pipe: Mutex::new(Some(Pipe {
                stdin,
                stdout: BufReader::new(stdout),
            })),
            exited,
            ending,
            browser_program: self.browser.clone(),
            profiles: self.profiles.clone(),
            browser: Mutex::new(None),
            has_view: self.desktop.is_some(),
            user: OnceLock::new(),
            apps: Apps::default(),
            proxy: self.proxy,
            bus: OnceCell::new(),
            a11y: std::sync::Mutex::new(A11yCache::default()),
            downloads_dir,
            downloads: Arc::new(std::sync::Mutex::new(Vec::new())),
            download_notify: Arc::new(Notify::new()),
        }))
    }
}

/// Removes what a daemon that died left at `dir`, then makes it afresh. No
/// screen can still be using it: only one daemon runs at a time.
fn fresh_private_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs::DirBuilder::new().mode(0o700).create(dir)
}

pub(crate) struct ScreenChild {
    pid: u32,
    /// The screen's process group, which every app on it joins.
    pub(crate) group: Pid,
    /// The screen's own directory: its socket, and its apps' runtime dir.
    pub(crate) dir: PathBuf,
    /// `None` once the screen broke the protocol or stopped answering: the
    /// pipe may be out of step, so nothing more is asked of it.
    pipe: Mutex<Option<Pipe>>,
    exited: watch::Receiver<bool>,
    /// Set once its teardown begins, which ends the pages still loading.
    ending: watch::Sender<bool>,
    /// The browser to start, if the daemon was told one.
    pub(crate) browser_program: Option<PathBuf>,
    /// The folder of the saved profiles.
    pub(crate) profiles: Option<PathBuf>,
    /// The browser, once a page was opened.
    pub(crate) browser: Mutex<Option<Browser>>,
    /// Whether it may open a live view: it has a desktop.
    has_view: bool,
    /// The user's input in the live view, from when the screen is up.
    user: OnceLock<UserLink>,
    /// The apps started on it, for the user's app limits.
    pub(crate) apps: Apps,
    /// The daemon's filtering proxy, which the browser goes through.
    pub(crate) proxy: SocketAddr,
    /// Private per-screen session bus (FileChooser portal) and AT-SPI bus.
    pub(crate) bus: OnceCell<ScreenBus>,
    /// Latest accessibility controls scan, for `press_control(id=...)`.
    pub(crate) a11y: std::sync::Mutex<A11yCache>,
    /// Private persistent directory where this session's browser downloads land.
    pub(crate) downloads_dir: PathBuf,
    /// Browser downloads tracked during this session (survives browser exit).
    pub(crate) downloads: Arc<std::sync::Mutex<Vec<TrackedDownload>>>,
    /// Wakes `downloads(wait_ms)` whenever download state changes.
    pub(crate) download_notify: Arc<Notify>,
}

pub(crate) struct Pipe {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// What the screen answered.
enum Answer {
    Png(Vec<u8>),
    Raw(Vec<u8>),
    Json(Vec<u8>),
    Status(Status),
    Done(u64),
}

/// The screen answered, but not what was asked; `Pipe::ask` rules it out.
fn mismatch() -> ScreenError {
    ScreenError("the screen's answer doesn't fit the question".to_owned())
}

impl Pipe {
    async fn read_line(&mut self) -> Result<String, ScreenError> {
        let mut line = String::new();
        match self.stdout.read_line(&mut line).await {
            Ok(0) => Err(ScreenError("the screen closed its output".to_owned())),
            Ok(_) => Ok(line),
            Err(e) => Err(ScreenError(format!("can't read from the screen: {e}"))),
        }
    }

    /// Sends `request`; `Err` if the pipe broke or the answer doesn't fit
    /// the request, `Ok(Err)` if the screen answered with an error.
    async fn ask(&mut self, request: &Request) -> Result<Result<Answer, String>, ScreenError> {
        let wrote = async {
            self.stdin.write_all(request.line().as_bytes()).await?;
            self.stdin.flush().await
        };
        wrote
            .await
            .map_err(|e| ScreenError(format!("can't write to the screen: {e}")))?;
        let line = self.read_line().await?;
        match (request, Reply::parse(&line)) {
            (Request::Screenshot, Some(Reply::Png(len))) if len <= MAX_REPLY => {
                let mut bytes = vec![0; len];
                self.stdout
                    .read_exact(&mut bytes)
                    .await
                    .map_err(|e| ScreenError(format!("can't read from the screen: {e}")))?;
                Ok(Ok(Answer::Png(bytes)))
            }
            (Request::Crop { .. }, Some(Reply::Raw(len))) if len <= MAX_REPLY => {
                let mut bytes = vec![0; len];
                self.stdout
                    .read_exact(&mut bytes)
                    .await
                    .map_err(|e| ScreenError(format!("can't read from the screen: {e}")))?;
                Ok(Ok(Answer::Raw(bytes)))
            }
            (Request::GetClipboard, Some(Reply::Json(len))) if len <= MAX_REPLY => {
                let mut bytes = vec![0; len];
                self.stdout
                    .read_exact(&mut bytes)
                    .await
                    .map_err(|e| ScreenError(format!("can't read from the screen: {e}")))?;
                Ok(Ok(Answer::Json(bytes)))
            }
            (Request::Status, Some(Reply::Status(status))) => Ok(Ok(Answer::Status(status))),
            (Request::Windows, Some(Reply::Json(len))) if len <= MAX_REPLY => {
                let mut bytes = vec![0; len];
                self.stdout
                    .read_exact(&mut bytes)
                    .await
                    .map_err(|e| ScreenError(format!("can't read from the screen: {e}")))?;
                Ok(Ok(Answer::Json(bytes)))
            }
            (
                Request::Act(_)
                | Request::Press(_)
                | Request::Moves(_)
                | Request::Release(_)
                | Request::KeyDown(_)
                | Request::KeyUp(_)
                | Request::FocusWindow(_)
                | Request::View(_)
                | Request::CloseView
                | Request::ReleaseButtons
                | Request::SetClipboard(_),
                Some(Reply::Done(commits)),
            ) => Ok(Ok(Answer::Done(commits))),
            (_, Some(Reply::Error(why))) => Ok(Err(why)),
            _ => Err(ScreenError(format!(
                "the screen answered {:?} to {:?}",
                line.trim_end(),
                request.line().trim_end()
            ))),
        }
    }
}

impl ScreenChild {
    /// The Wayland socket apps connect to.
    pub(crate) fn socket(&self) -> PathBuf {
        self.dir.join(SOCKET)
    }

    /// The runtime dir apps on the screen get in place of the user's.
    pub(crate) fn app_runtime_dir(&self) -> PathBuf {
        self.dir.join("run")
    }

    /// Connects to the screen's user socket, if it has a view. Before any
    /// app starts, so none can connect in the daemon's place: a screen still
    /// listening there would let an app pose as the daemon, so failing to
    /// connect fails the screen.
    async fn link_user(&self) -> Result<(), ScreenError> {
        if !self.has_view {
            return Ok(());
        }
        let path = self.dir.join(USER_SOCKET);
        let link = UserLink::connect(&path)
            .await
            .map_err(|e| ScreenError(format!("can't connect to {}: {e}", path.display())))?;
        let _ = self.user.set(link);
        Ok(())
    }

    pub(crate) async fn status(&self) -> Result<Status, ScreenError> {
        self.status_on(&mut *self.pipe.lock().await).await
    }

    /// The status, with the pipe already locked.
    pub(crate) async fn status_on(&self, pipe: &mut Option<Pipe>) -> Result<Status, ScreenError> {
        match self.ask_on(pipe, &Request::Status).await? {
            Answer::Status(status) => Ok(status),
            _ => Err(mismatch()),
        }
    }

    async fn png(&self) -> Result<Vec<u8>, ScreenError> {
        match self
            .ask_on(&mut *self.pipe.lock().await, &Request::Screenshot)
            .await?
        {
            Answer::Png(png) => Ok(png),
            _ => Err(mismatch()),
        }
    }

    async fn get_clipboard_text(&self) -> Result<Option<String>, ScreenError> {
        match self
            .ask_on(&mut *self.pipe.lock().await, &Request::GetClipboard)
            .await?
        {
            Answer::Json(bytes) => {
                let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
                    ScreenError(format!("the screen returned invalid clipboard JSON: {e}"))
                })?;
                match value.get("text") {
                    Some(serde_json::Value::String(text)) => Ok(Some(text.clone())),
                    Some(serde_json::Value::Null) => Ok(None),
                    _ => Err(ScreenError(
                        "the screen returned malformed clipboard JSON".to_owned(),
                    )),
                }
            }
            _ => Err(mismatch()),
        }
    }

    async fn set_clipboard_text(&self, text: &str) -> Result<(), ScreenError> {
        match self
            .ask_on(
                &mut *self.pipe.lock().await,
                &Request::SetClipboard(text.to_owned()),
            )
            .await?
        {
            Answer::Done(_) => Ok(()),
            _ => Err(mismatch()),
        }
    }

    async fn list_windows(&self) -> Result<Vec<WindowInfo>, ScreenError> {
        let bytes = match self
            .ask_on(&mut *self.pipe.lock().await, &Request::Windows)
            .await?
        {
            Answer::Json(bytes) => bytes,
            _ => return Err(mismatch()),
        };
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| ScreenError(format!("the screen returned bad window json: {e}")))?;
        let Some(entries) = value.as_array() else {
            return Err(ScreenError(
                "the screen's window list isn't a JSON array".to_owned(),
            ));
        };
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            let Some(id) = entry.get("id").and_then(serde_json::Value::as_u64) else {
                continue;
            };
            let app_id = entry
                .get("app_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let title = entry
                .get("title")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let front = entry
                .get("front")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let pid = entry
                .get("pid")
                .and_then(serde_json::Value::as_u64)
                .and_then(|p| u32::try_from(p).ok());
            let app = pid.and_then(|pid| self.apps.of(pid));
            out.push(WindowInfo {
                id,
                app_id,
                app,
                title,
                front,
            });
        }
        Ok(out)
    }

    async fn focus_window_with_gate(
        &self,
        id: u64,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        {
            let mut pipe = self.pipe.lock().await;
            match self.ask_on(&mut pipe, &Request::FocusWindow(id)).await? {
                Answer::Done(_) => {}
                _ => return Err(mismatch()),
            }
            self.wait_read(&mut pipe, gate).await?;
        }
        if let Ok(mut cache) = self.a11y.lock() {
            *cache = A11yCache::default();
        }
        Ok(())
    }

    async fn crop_patch(&self, x: u32, y: u32, side: u32) -> Result<CropPatch, ScreenError> {
        let (width, height) = SIZE;
        let expected = (side as usize)
            .checked_mul(side as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| ScreenError(format!("invalid crop side {side}")))?;
        let start = |at: u32, size: u32| at.saturating_sub(side / 2).min(size.saturating_sub(side));
        let (left, top) = (start(x, width), start(y, height));
        match self
            .ask_on(
                &mut *self.pipe.lock().await,
                &Request::Crop { left, top, side },
            )
            .await?
        {
            Answer::Raw(rgba) if rgba.len() == expected => Ok(CropPatch { left, top, rgba }),
            Answer::Raw(rgba) => Err(ScreenError(format!(
                "the screen returned {} crop bytes, expected {expected}",
                rgba.len()
            ))),
            _ => Err(mismatch()),
        }
    }

    /// Does `action` and waits for the app's response, as [`Self::act_batch_then_settle`];
    /// then, if the browser was in front and the input sent one of its tabs
    /// to a new page, waits until that page has loaded (see `navigation`).
    pub(crate) async fn act_and_settle(
        &self,
        action: Action,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        let watch = if matches!(
            action,
            Action::Move(_) | Action::Drag(_) | Action::DragHold(_) | Action::MouseDown { .. }
        ) {
            None
        } else {
            self.watch_navigation().await
        };
        self.act_batch_then_settle(vec![action], gate).await?;
        match watch {
            Some(watch) => self.follow_navigation(watch, gate).await,
            None => Ok(()),
        }
    }

    /// Does `action` through `gate` and waits only for the app to read it
    /// (skipping `settle`), used for intermediate steps of a `batch`.
    pub(crate) async fn act_fast(
        &self,
        action: Action,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        let watch = if matches!(
            action,
            Action::Move(_) | Action::Drag(_) | Action::DragHold(_) | Action::MouseDown { .. }
        ) {
            None
        } else {
            self.watch_navigation().await
        };
        {
            let mut pipe = self.pipe.lock().await;
            self.send_parts(&mut pipe, vec![action], false, gate)
                .await?;
            self.wait_read(&mut pipe, gate).await?;
        }
        match watch {
            Some(watch) => self.follow_navigation(watch, gate).await,
            None => Ok(()),
        }
    }

    /// Runs a sequence of input `actions` through `gate` with a single settle
    /// and navigation follow at the end (used by `press_control` text fill).
    pub(crate) async fn act_batch_and_settle(
        &self,
        actions: Vec<Action>,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        let watch = self.watch_navigation().await;
        self.act_batch_then_settle(actions, gate).await?;
        match watch {
            Some(watch) => self.follow_navigation(watch, gate).await,
            None => Ok(()),
        }
    }

    /// Runs a sequence of input `actions` through `gate` and waits only for the
    /// app to read them (skipping `settle` and navigation watch), used for
    /// intermediate non-submitting `press_control` fills in a `batch`.
    pub(crate) async fn act_batch_fast(
        &self,
        actions: Vec<Action>,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        let mut pipe = self.pipe.lock().await;
        self.send_parts(&mut pipe, actions, false, gate).await?;
        self.wait_read(&mut pipe, gate).await
    }

    /// Does `actions`, asking `gate` before each input part (except release),
    /// waiting for the app to read between parts, and settling once at the end.
    async fn act_batch_then_settle(
        &self,
        actions: Vec<Action>,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        let mut pipe = self.pipe.lock().await;
        let first = self.send_parts(&mut pipe, actions, true, gate).await?;
        if let Some(since) = first {
            self.settle(&mut pipe, since, gate).await?;
        }
        Ok(())
    }

    /// Sends every part of `actions` through `gate` on `pipe`, returning the
    /// commit count before the first part was processed by the app.
    async fn send_parts(
        &self,
        pipe: &mut Option<Pipe>,
        actions: Vec<Action>,
        dnd_dwell: bool,
        gate: &dyn InputGate,
    ) -> Result<Option<u64>, ScreenError> {
        let mut all_parts = Vec::new();
        for action in actions {
            all_parts.extend(parts(action, dnd_dwell)?);
        }
        let mut first = None;
        let mut held = None;
        let mut held_key: Option<String> = None;
        let mut next_at: Option<Instant> = None;
        let mut hold_after_read: Option<Duration> = None;
        for (n, part) in all_parts.into_iter().enumerate() {
            if n > 0 {
                self.wait_read(pipe, gate).await?;
                let deadline = match (next_at.take(), hold_after_read.take()) {
                    (_, Some(dur)) => Some(Instant::now() + dur),
                    (Some(dl), None) => Some(dl),
                    (None, None) => None,
                };
                if let Some(deadline) = deadline {
                    while !gate.stopped() {
                        let now = Instant::now();
                        if now >= deadline {
                            break;
                        }
                        tokio::time::sleep((deadline - now).min(HOLD_STOP_POLL)).await;
                    }
                }
            }
            let request = part.request;
            let holds = matches!(request, Request::Press(_) | Request::KeyDown(_));
            let release = matches!(request, Request::Release(_) | Request::KeyUp(_));
            if !release && !gate.ask(holds).await {
                if let Some(at) = held.take() {
                    let _ = self.ask_on(pipe, &Request::Release(at)).await;
                }
                if let Some(combo) = held_key.take() {
                    let _ = self.ask_on(pipe, &Request::KeyUp(combo)).await;
                }
                return Err(ScreenError("the input was stopped".to_owned()));
            }
            let commits = match self.ask_on(pipe, &request).await {
                Ok(Answer::Done(commits)) => commits,
                Ok(_) => {
                    if holds {
                        gate.released().await;
                    }
                    return Err(mismatch());
                }
                Err(err) => {
                    if holds {
                        gate.released().await;
                    }
                    if let Some(at) = held.take() {
                        let _ = self.ask_on(pipe, &Request::Release(at)).await;
                        gate.released().await;
                    }
                    if let Some(combo) = held_key.take() {
                        let _ = self.ask_on(pipe, &Request::KeyUp(combo)).await;
                        gate.released().await;
                    }
                    return Err(err);
                }
            };
            first.get_or_insert(commits);
            match &request {
                Request::Press(at) => held = Some(*at),
                Request::Act(Action::Move(at)) if held.is_some() => held = Some(*at),
                Request::Moves(pts) if held.is_some() => held = pts.last().copied().or(held),
                Request::Release(_) => held = None,
                Request::KeyDown(combo) => held_key = Some(combo.clone()),
                Request::KeyUp(_) => held_key = None,
                _ => {}
            }
            if release {
                gate.released().await;
                if gate.stopped() {
                    return Err(ScreenError("the input was stopped".to_owned()));
                }
            }
            if !part.pace.is_zero() {
                if matches!(request, Request::KeyDown(_)) {
                    hold_after_read = Some(part.pace);
                } else {
                    next_at = Some(Instant::now() + part.pace);
                }
            }
        }
        Ok(first)
    }

    /// Waits for apps to draw past `since` and settle, or `REACT` if unchanged.
    pub(crate) async fn settled_since(
        &self,
        since: u64,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        let mut pipe = self.pipe.lock().await;
        self.settle(&mut pipe, since, gate).await
    }

    async fn ask_on(
        &self,
        pipe: &mut Option<Pipe>,
        request: &Request,
    ) -> Result<Answer, ScreenError> {
        let Some(open) = pipe.as_mut() else {
            return Err(ScreenError("the screen stopped answering".to_owned()));
        };
        let broke = match timeout(ANSWER_TIME, open.ask(request)).await {
            Ok(Ok(answer)) => return answer.map_err(ScreenError),
            Ok(Err(broke)) => broke,
            Err(_) => ScreenError(format!(
                "the screen didn't answer within {}s",
                ANSWER_TIME.as_secs()
            )),
        };
        self.give_up(pipe, &broke);
        Err(broke)
    }

    /// The pipe can't be trusted any more. Stops using it, and kills the
    /// screen: its session then ends, as for any screen that exits, instead
    /// of failing every call from now on.
    fn give_up(&self, pipe: &mut Option<Pipe>, why: &ScreenError) {
        warn!(
            "screen {} stopped making sense ({why}); killing it",
            self.pid
        );
        *pipe = None;
        self.kill_group();
    }

    /// Runs `call`, unless the teardown begins first.
    async fn until_teardown<T>(
        &self,
        call: impl Future<Output = Result<T, ScreenError>>,
    ) -> Result<T, ScreenError> {
        let mut ending = self.ending.subscribe();
        tokio::select! {
            done = call => done,
            _ = ending.wait_for(|ending| *ending) => {
                Err(ScreenError("the session is ending".to_owned()))
            }
        }
    }

    /// Sends SIGKILL to the screen's group; `false` once nothing in it is
    /// left that may be signalled. Until the screen is reaped, the group is
    /// surely its own. After that, it is only while something is still in it.
    fn kill_group(&self) -> bool {
        let reaped = *self.exited.borrow();
        if reaped && test_kill_process_group(self.group).is_err() {
            return false;
        }
        let _ = kill_process_group(self.group, Signal::KILL);
        true
    }
}

impl Screen for ScreenChild {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async move { self.png().await.map(Png) })
    }

    fn act(&self, action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(self.act_and_settle(action, &Open))
    }

    fn act_fast(&self, action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(self.act_fast(action, &Open))
    }

    fn settles_actions(&self) -> bool {
        true
    }

    fn reference_crop(
        &self,
        x: u32,
        y: u32,
        side: u32,
    ) -> BoxFuture<'_, Result<Option<CropPatch>, ScreenError>> {
        Box::pin(async move { self.crop_patch(x, y, side).await.map(Some) })
    }

    fn launch(&self, app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(self.start_app(app))
    }

    fn open_page(&self, page: WebPage) -> BoxFuture<'_, Result<OpenedPage, ScreenError>> {
        Box::pin(self.until_teardown(self.open_web_page(page, &Open)))
    }

    fn tabs(&self) -> BoxFuture<'_, Result<Vec<BrowserTab>, ScreenError>> {
        Box::pin(self.until_teardown(self.list_browser_tabs()))
    }

    fn switch_tab(
        &self,
        selector: TabSelector,
        close: bool,
    ) -> BoxFuture<'_, Result<BrowserTab, ScreenError>> {
        Box::pin(self.until_teardown(self.switch_browser_tab(selector, close, &Open)))
    }

    fn front_app(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move { self.apps.of(self.status().await.ok()?.front?) })
    }

    fn windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, ScreenError>> {
        Box::pin(self.list_windows())
    }

    fn focus_window(&self, id: u64) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(self.focus_window_with_gate(id, &Open))
    }

    fn controls(
        &self,
        find: Option<String>,
        role: Option<String>,
    ) -> BoxFuture<'_, Result<Option<Vec<Control>>, ScreenError>> {
        Box::pin(self.list_controls(find, role, usize::MAX))
    }

    fn controls_limited(
        &self,
        find: Option<String>,
        role: Option<String>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Option<Vec<Control>>, ScreenError>> {
        Box::pin(self.list_controls(find, role, limit))
    }

    fn read_text(&self) -> BoxFuture<'_, Result<Option<String>, ScreenError>> {
        Box::pin(async move { self.read_screen_text(&ReadTextQuery::default()).await })
    }

    fn read_text_query<'a>(
        &'a self,
        query: &'a ReadTextQuery,
    ) -> BoxFuture<'a, Result<Option<String>, ScreenError>> {
        Box::pin(self.read_screen_text(query))
    }

    fn read_clipboard(&self) -> BoxFuture<'_, Result<Option<String>, ScreenError>> {
        Box::pin(self.get_clipboard_text())
    }

    fn set_clipboard(&self, text: &str) -> BoxFuture<'_, Result<(), ScreenError>> {
        let text = text.to_owned();
        Box::pin(async move { self.set_clipboard_text(&text).await })
    }

    fn press_control(
        &self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        Box::pin(self.press_a11y_control(target, text, enter, true, &Open))
    }

    fn press_control_fast(
        &self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        Box::pin(self.press_a11y_control(target, text, enter, false, &Open))
    }

    fn upload_files(
        &self,
        target: ControlTarget,
        files: Vec<String>,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        Box::pin(self.upload_a11y_files(target, files, &Open))
    }

    fn downloads(&self, wait: Duration) -> BoxFuture<'_, Result<Vec<DownloadInfo>, ScreenError>> {
        Box::pin(self.list_downloads(wait, &Open))
    }

    fn wait_for(
        &self,
        condition: WaitCondition,
    ) -> BoxFuture<'_, Result<WaitOutcome, ScreenError>> {
        Box::pin(self.until_teardown(self.wait_for_condition(condition, &Open)))
    }
}

impl ScreenProcess for ScreenChild {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn started(&self) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async move {
            let mut pipe = self.pipe.lock().await;
            let Some(open) = pipe.as_mut() else {
                return Err(ScreenError("the screen stopped answering".to_owned()));
            };
            let broke = match timeout(START_TIME, open.read_line()).await {
                Ok(Ok(line)) if line.trim_end() == READY => match self.link_user().await {
                    Ok(()) => return Ok(()),
                    Err(e) => e,
                },
                Ok(Ok(line)) => ScreenError(format!(
                    "the screen said {:?} instead of {READY:?}",
                    line.trim_end()
                )),
                Ok(Err(e)) => e,
                Err(_) => ScreenError(format!(
                    "the screen didn't start within {}s",
                    START_TIME.as_secs()
                )),
            };
            self.give_up(&mut pipe, &broke);
            Err(broke)
        })
    }

    fn verify(&self) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async move {
            let shot = self.png().await?;
            match png_size(&shot) {
                Some(size) if size == SIZE => Ok(()),
                Some((w, h)) => Err(ScreenError(format!(
                    "the screen is {w}x{h}, not {}x{}",
                    SIZE.0, SIZE.1
                ))),
                None => Err(ScreenError(
                    "the screen's screenshot isn't a PNG".to_owned(),
                )),
            }
        })
    }

    fn open_view(&self, title: String) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async move {
            match self
                .ask_on(&mut *self.pipe.lock().await, &Request::View(title))
                .await?
            {
                Answer::Done(_) => Ok(()),
                _ => Err(mismatch()),
            }
        })
    }

    fn close_view(&self) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async move {
            match self
                .ask_on(&mut *self.pipe.lock().await, &Request::CloseView)
                .await?
            {
                Answer::Done(_) => Ok(()),
                _ => Err(mismatch()),
            }
        })
    }

    fn release_buttons(&self) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async move {
            match self
                .ask_on(&mut *self.pipe.lock().await, &Request::ReleaseButtons)
                .await?
            {
                Answer::Done(_) => Ok(()),
                _ => Err(mismatch()),
            }
        })
    }

    fn act_gated<'a>(
        &'a self,
        action: Action,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<(), ScreenError>> {
        Box::pin(self.act_and_settle(action, gate))
    }

    fn act_fast_gated<'a>(
        &'a self,
        action: Action,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<(), ScreenError>> {
        Box::pin(self.act_fast(action, gate))
    }

    fn open_page_gated(
        &self,
        page: WebPage,
        gate: Arc<dyn InputGate>,
    ) -> BoxFuture<'_, Result<OpenedPage, ScreenError>> {
        Box::pin(async move {
            self.until_teardown(self.open_web_page(page, gate.as_ref()))
                .await
        })
    }

    fn switch_tab_gated(
        &self,
        selector: TabSelector,
        close: bool,
        gate: Arc<dyn InputGate>,
    ) -> BoxFuture<'_, Result<BrowserTab, ScreenError>> {
        Box::pin(async move {
            self.until_teardown(self.switch_browser_tab(selector, close, gate.as_ref()))
                .await
        })
    }

    fn press_control_gated<'a>(
        &'a self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<PressedControl, ScreenError>> {
        Box::pin(self.press_a11y_control(target, text, enter, true, gate))
    }

    fn press_control_fast_gated<'a>(
        &'a self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<PressedControl, ScreenError>> {
        Box::pin(self.press_a11y_control(target, text, enter, false, gate))
    }

    fn upload_files_gated<'a>(
        &'a self,
        target: ControlTarget,
        files: Vec<String>,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<PressedControl, ScreenError>> {
        Box::pin(self.upload_a11y_files(target, files, gate))
    }

    fn downloads_gated<'a>(
        &'a self,
        wait: Duration,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<Vec<DownloadInfo>, ScreenError>> {
        Box::pin(self.list_downloads(wait, gate))
    }

    fn wait_for_gated<'a>(
        &'a self,
        condition: WaitCondition,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<WaitOutcome, ScreenError>> {
        Box::pin(self.until_teardown(self.wait_for_condition(condition, gate)))
    }

    fn focus_window_gated<'a>(
        &'a self,
        id: u64,
        gate: &'a dyn InputGate,
    ) -> BoxFuture<'a, Result<(), ScreenError>> {
        Box::pin(self.focus_window_with_gate(id, gate))
    }

    fn user_input(&self) -> BoxFuture<'_, Option<UserInput>> {
        Box::pin(async move {
            match self.user.get() {
                Some(link) => link.next().await,
                None => None,
            }
        })
    }

    fn tell_view(&self, notice: ViewNotice) {
        if let Some(link) = self.user.get() {
            link.tell(notice);
        }
    }

    fn exited(&self) -> BoxFuture<'_, ()> {
        let mut exited = self.exited.clone();
        Box::pin(async move {
            // An error means the watcher is gone, which it is only once the process is.
            let _ = exited.wait_for(|gone| *gone).await;
        })
    }

    fn teardown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            // A page still loading holds the browser, which is closed next.
            self.ending.send_replace(true);
            // A browser on a saved profile writes its cookies as it closes.
            self.close_saved_browser().await;
            // Until the screen is reaped and nothing it started is left, in
            // its process group or out of it.
            while self.kill_group() | self.kill_strays() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // A killed screen leaves its socket and lock file behind.
            if let Err(e) = fs::remove_dir_all(&self.dir)
                && e.kind() != io::ErrorKind::NotFound
            {
                warn!("can't remove {}: {e}", self.dir.display());
            }
            // Keep downloaded files after session teardown; only prune the
            // persistent session downloads directory if nothing was downloaded.
            let _ = fs::remove_dir(&self.downloads_dir);
        })
    }
}

/// A gate that lets every input through.
pub(crate) struct Open;

impl InputGate for Open {
    fn ask(&self, _holds: bool) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }

    fn released(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// The width and height in a PNG's header.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if png.get(..8)? != SIGNATURE || png.get(12..16)? != b"IHDR" {
        return None;
    }
    let be = |at: usize| {
        png.get(at..at + 4)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_be_bytes)
    };
    Some((be(16)?, be(20)?))
}
