//! A fake session and screen for driving `run_workflow` through
//! `tools::Registry` directly, as spec193/fake.rs does for the recording.
//!
//! The screen shows one picture at a time, a plain colour, numbered. Each
//! action it is given shows the next picture; then, if it is set to change
//! `k` times, each of its next `k` looks shows yet another one before it
//! holds still. It keeps every action and every look, in order, with the
//! time, so a test can count the looks between two steps.
//!
//! The session owns a `tools::Recording`, a real
//! `adapters::workflows::WorkflowStore` on a temporary folder, a short
//! `Settle`, the user's limits (none, read-only, or allowed sites), and can
//! stop or hold (take over) the `n`th call it is asked to admit.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use adapters::workflows::WorkflowStore;
use domain::limits::{Action as Limited, Refusal as LimitRefusal};
use domain::workflows::WorkflowName;
use ports::{
    Action, AppCommand, BoxFuture, Launched, OpenedPage, Png, Screen, ScreenError, WebPage,
    Workflows,
};
use serde_json::{Map, Value};
use tools::{Admit, Call, Outcome, Recording, Refusal, Registry, Settle, ToolOutput};

/// The fake screen's size: small, so that looks are cheap.
pub const WIDTH: u32 = 96;
pub const HEIGHT: u32 = 64;

/// A click at this `x` fails on the fake screen.
pub const FAILING_X: u32 = 1111;

/// The fake session's settle: short, so the tests are quick.
pub const SHORT: Settle = Settle {
    interval: Duration::from_millis(10),
    limit: Duration::from_millis(300),
};

/// What the user stops the agent with, as the fake's refusal says it.
pub const STOPPED: &str = "The user stopped you.";

/// Picture `n`'s one colour.
pub fn picture_colour(n: u32) -> [u8; 3] {
    let [a, b, c, _] = n.to_le_bytes();
    [a, b, c ^ 0x5a]
}

/// Picture `n` as 8-bit RGB pixels: every pixel the same colour.
pub fn picture_rgb(n: u32) -> Vec<u8> {
    picture_colour(n)
        .into_iter()
        .cycle()
        .take((WIDTH * HEIGHT * 3) as usize)
        .collect()
}

/// Picture `n` as a PNG, 8-bit RGB as a real screen gives it. `other`: the
/// same pixels, encoded differently (other filter and compression), so the
/// PNG bytes differ.
pub fn picture_png(n: u32, other: bool) -> Vec<u8> {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, WIDTH, HEIGHT);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    if other {
        encoder.set_filter(png::FilterType::Paeth);
        encoder.set_compression(png::Compression::Best);
    } else {
        encoder.set_filter(png::FilterType::NoFilter);
        encoder.set_compression(png::Compression::Fast);
    }
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&picture_rgb(n)).unwrap();
    writer.finish().unwrap();
    png
}

/// A 64×64 8-bit RGBA PNG (a step's reference image), or one `side` wide.
pub fn reference_png(side: u32) -> Vec<u8> {
    let rgba: Vec<u8> = (0..side * side)
        .flat_map(|i| [i as u8, (i >> 8) as u8, 7, 255])
        .collect();
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, side, side);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&rgba).unwrap();
    writer.finish().unwrap();
    png
}

/// A 64×64 8-bit RGBA PNG of picture `n`'s colour: the reference image of
/// a step whose area matches the screen (#196) while it shows picture `n`.
pub fn picture_reference(n: u32) -> Vec<u8> {
    let [r, g, b] = picture_colour(n);
    let rgba = [r, g, b, 255].repeat(64 * 64);
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 64, 64);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&rgba).unwrap();
    writer.finish().unwrap();
    png
}

/// What happened on the fake screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// An action, launch or page it was given that worked: `Type("Ada")`,
    /// `Key("Tab")`, `Open(url)`, …
    Did(Did),
    /// A screenshot was taken (whoever took it).
    Look,
}

/// An action that reached the screen, in the terms a test checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Did {
    Act(Action),
    Launch(String),
    Open(String),
}

/// How the screen's looks after an action go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    /// It changes this many times, a look apart, then holds still.
    Changes(u32),
    /// It changes on every look.
    NeverSettles,
    /// The first look after each action fails (no screenshot).
    FirstLookFails,
    /// The first look after each action isn't a PNG.
    FirstLookUndecodable,
}

struct State {
    /// The picture it shows.
    picture: u32,
    /// Changes still to come, one per look.
    pending: u32,
    /// Looks since the last action.
    looks_since: u32,
    after: After,
    /// Encode every other look differently.
    reencode: bool,
    /// Looks taken in all, for `reencode`.
    looks: u32,
    /// After look `.0` (1 is the first in all), show picture `.1`.
    jump: Option<(u32, u32)>,
    /// How long each screenshot takes to come back.
    look_takes: Duration,
    events: Vec<(Event, Instant)>,
}

/// A screen that does what it is told, and whose pictures change as set.
pub struct FakeScreen {
    state: Mutex<State>,
    /// How many times the guard ended a call on it.
    end_calls: AtomicUsize,
    /// `end_call` says the user stopped the call.
    stop_at_end: AtomicBool,
}

impl FakeScreen {
    fn new() -> Self {
        Self {
            state: Mutex::new(State {
                picture: 0,
                pending: 0,
                looks_since: 0,
                after: After::Changes(0),
                reencode: false,
                looks: 0,
                jump: None,
                look_takes: Duration::ZERO,
                events: Vec::new(),
            }),
            end_calls: AtomicUsize::new(0),
            stop_at_end: AtomicBool::new(false),
        }
    }

    fn did(&self, did: Did) {
        let mut s = self.state.lock().unwrap();
        s.picture += 1;
        s.pending = match s.after {
            After::Changes(k) => k,
            After::NeverSettles => u32::MAX,
            After::FirstLookFails | After::FirstLookUndecodable => 0,
        };
        s.looks_since = 0;
        s.events.push((Event::Did(did), Instant::now()));
    }

    /// The PNG of the picture it shows now, as its next ordinary look gives
    /// it.
    pub fn current_png(&self) -> Vec<u8> {
        picture_png(self.state.lock().unwrap().picture, false)
    }

    /// Everything that happened on it, in order, with the time.
    pub fn timeline(&self) -> Vec<(Event, Instant)> {
        self.state.lock().unwrap().events.clone()
    }

    /// Everything that happened on it, in order.
    pub fn events(&self) -> Vec<Event> {
        self.timeline().into_iter().map(|(e, _)| e).collect()
    }

    /// The actions it was given, in order.
    pub fn done(&self) -> Vec<Did> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                Event::Did(did) => Some(did),
                Event::Look => None,
            })
            .collect()
    }

    /// The looks before the first action, then after each action (up to
    /// the next one, or the end).
    pub fn looks_between(&self) -> Vec<usize> {
        let mut counts = vec![0];
        for event in self.events() {
            match event {
                Event::Look => *counts.last_mut().unwrap() += 1,
                Event::Did(_) => counts.push(0),
            }
        }
        counts
    }

    /// How many times the guard ended a call on it.
    pub fn end_calls(&self) -> usize {
        self.end_calls.load(Ordering::SeqCst)
    }
}

impl Screen for FakeScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        let shot = {
            let mut s = self.state.lock().unwrap();
            s.events.push((Event::Look, Instant::now()));
            s.looks += 1;
            s.looks_since += 1;
            let first = s.looks_since == 1 && s.events.iter().any(|(e, _)| *e != Event::Look);
            let shot = match s.after {
                After::FirstLookFails if first => Err(ScreenError("no screenshot".to_owned())),
                After::FirstLookUndecodable if first => Ok(Png(b"not a png".to_vec())),
                _ => Ok(Png(picture_png(
                    s.picture,
                    s.reencode && s.looks.is_multiple_of(2),
                ))),
            };
            if s.pending > 0 {
                s.picture += 1;
                s.pending -= 1;
            }
            if let Some((look, picture)) = s.jump
                && look == s.looks
            {
                s.picture = picture;
            }
            (shot, s.look_takes)
        };
        let (shot, takes) = shot;
        Box::pin(async move {
            if !takes.is_zero() {
                tokio::time::sleep(takes).await;
            }
            shot
        })
    }

    fn act(&self, action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async move {
            if let Action::Click { at, .. } = action
                && at.x == FAILING_X
            {
                return Err(ScreenError("that click fails".to_owned()));
            }
            self.did(Did::Act(action));
            Ok(())
        })
    }

    fn launch(&self, app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async move {
            self.did(Did::Launch(app.program));
            Ok(Launched::Window { pid: 4242 })
        })
    }

    fn open_page(&self, page: WebPage) -> BoxFuture<'_, Result<OpenedPage, ScreenError>> {
        Box::pin(async move {
            self.did(Did::Open(page.url.clone()));
            Ok(OpenedPage {
                url: page.url,
                title: "Page".to_owned(),
                loaded: true,
            })
        })
    }

    fn end_call(&self) -> BoxFuture<'_, Option<String>> {
        self.end_calls.fetch_add(1, Ordering::SeqCst);
        let stopped = self.stop_at_end.load(Ordering::SeqCst);
        Box::pin(async move { stopped.then(|| STOPPED.to_owned()) })
    }
}

/// The user's limits, as the fake session applies them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Limits {
    None,
    /// Look, nothing else.
    ReadOnly,
    /// Pages on these hosts only.
    Sites(Vec<String>),
}

/// One record of the fake's action log.
#[derive(Clone, Debug, PartialEq)]
pub struct Logged {
    pub tool: String,
    pub arguments: Option<Map<String, Value>>,
    pub result: Outcome,
    pub picture: bool,
}

/// One session: its screen, recording, store, settle, limits and log.
pub struct Session {
    pub screen: Arc<FakeScreen>,
    pub recording: Recording,
    /// The store's folder; `None`: the session has no store.
    dir: Option<tempfile::TempDir>,
    store: Option<WorkflowStore>,
    settle: Settle,
    limits: Mutex<Limits>,
    /// Calls asked to be admitted so far.
    admissions: AtomicUsize,
    /// From this admission on (1 is the first), the user's stop refuses.
    stop_from: Mutex<Option<usize>>,
    /// This admission waits while the user has the screen.
    hold_at: Mutex<Option<usize>>,
    held: AtomicBool,
    logged: Mutex<Vec<Logged>>,
}

impl Session {
    /// A session with a store on a new temporary folder, and [`SHORT`].
    pub fn new() -> Self {
        Self::with(true, SHORT)
    }

    /// A session with no store at all.
    pub fn without_store() -> Self {
        Self::with(false, SHORT)
    }

    /// A session with a store, whose settle is `settle`.
    pub fn settling(settle: Settle) -> Self {
        Self::with(true, settle)
    }

    fn with(store: bool, settle: Settle) -> Self {
        let dir = store.then(|| tempfile::tempdir().unwrap());
        let store = dir
            .as_ref()
            .map(|d| WorkflowStore::new(d.path().join("workflows")));
        Self {
            screen: Arc::new(FakeScreen::new()),
            recording: Recording::new(),
            dir,
            store,
            settle,
            limits: Mutex::new(Limits::None),
            admissions: AtomicUsize::new(0),
            stop_from: Mutex::new(None),
            hold_at: Mutex::new(None),
            held: AtomicBool::new(false),
            logged: Mutex::new(Vec::new()),
        }
    }

    /// The store, which the session must have.
    pub fn store(&self) -> &WorkflowStore {
        self.store.as_ref().expect("a session with a store")
    }

    /// Saves workflow `name` as exactly these files, through the store.
    pub fn put(&self, name: &str, files: Vec<(String, Vec<u8>)>) {
        let name = WorkflowName::parse(name).expect("a valid name");
        self.store().save(&name, files).expect("saved");
    }

    /// Deletes workflow `name`, through the store.
    pub fn forget(&self, name: &str) {
        let name = WorkflowName::parse(name).expect("a valid name");
        self.store().forget(&name).expect("forgotten");
    }

    pub fn set_limits(&self, limits: Limits) {
        *self.limits.lock().unwrap() = limits;
    }

    pub fn set_after(&self, after: After) {
        self.screen.state.lock().unwrap().after = after;
    }

    /// Once look `look` (1 is the first the screen gives) is taken, the
    /// screen shows picture `picture`, with no action.
    pub fn set_picture_after_look(&self, look: u32, picture: u32) {
        self.screen.state.lock().unwrap().jump = Some((look, picture));
    }

    /// Each screenshot comes back `takes` after it is asked for (its look
    /// is timed when asked).
    pub fn set_look_takes(&self, takes: Duration) {
        self.screen.state.lock().unwrap().look_takes = takes;
    }

    /// Every other look gives the same pixels in other PNG bytes.
    pub fn set_reencode(&self, reencode: bool) {
        self.screen.state.lock().unwrap().reencode = reencode;
    }

    /// The user stops the agent: admission `n` (1 is the first call this
    /// session is asked to admit) and every one after it is refused.
    pub fn stop_from(&self, n: usize) {
        *self.stop_from.lock().unwrap() = Some(n);
    }

    /// The user takes over: admission `n` waits until [`Session::release`].
    pub fn hold_at(&self, n: usize) {
        *self.hold_at.lock().unwrap() = Some(n);
        self.held.store(true, Ordering::SeqCst);
    }

    /// The user hands the screen back.
    pub fn release(&self) {
        self.held.store(false, Ordering::SeqCst);
    }

    /// How many calls the session was asked to admit.
    pub fn admissions(&self) -> usize {
        self.admissions.load(Ordering::SeqCst)
    }

    /// Whether `end_call` says the user stopped the call.
    pub fn set_stop_at_end(&self, stop: bool) {
        self.screen.stop_at_end.store(stop, Ordering::SeqCst);
    }

    /// The action log's records so far.
    pub fn logged(&self) -> Vec<Logged> {
        self.logged.lock().unwrap().clone()
    }

    /// The tool of each action log record so far.
    pub fn logged_tools(&self) -> Vec<String> {
        self.logged().into_iter().map(|l| l.tool).collect()
    }

    /// Calls `tool` with `args` (a JSON object) through the guard.
    pub async fn call(&self, tool: &str, args: Value) -> Result<ToolOutput, tools::CallError> {
        let args: Map<String, Value> = args.as_object().cloned().expect("an object");
        Registry::builtin().call(self, tool, args).await
    }

    /// `run_workflow` of `name` with `inputs`.
    pub async fn run(&self, name: &str, inputs: Value) -> Result<ToolOutput, tools::CallError> {
        self.call(
            "run_workflow",
            serde_json::json!({"name": name, "inputs": inputs}),
        )
        .await
    }

    /// `run_workflow`'s description in `tools/list` for this session.
    pub fn description(&self) -> String {
        Registry::builtin()
            .list_for(self)
            .into_iter()
            .find(|t| t.name == "run_workflow")
            .expect("run_workflow is listed")
            .description
            .to_string()
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Admit for Session {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        Box::pin(async move { self.admit_call().await.map_err(|r| r.why) })
    }

    fn admit_call(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, Refusal>> {
        Box::pin(async move {
            let n = self.admissions.fetch_add(1, Ordering::SeqCst) + 1;
            if *self.hold_at.lock().unwrap() == Some(n) {
                while self.held.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
            if self.stop_from.lock().unwrap().is_some_and(|from| n >= from) {
                return Err(Refusal {
                    why: STOPPED.to_owned(),
                    stopped: true,
                });
            }
            Ok(self.screen.clone() as Arc<dyn Screen>)
        })
    }

    fn allows(&self, action: Limited<'_>) -> Result<(), LimitRefusal> {
        match (&*self.limits.lock().unwrap(), action) {
            (Limits::None, _) | (_, Limited::Look) => Ok(()),
            (Limits::ReadOnly, _) => Err(LimitRefusal::ReadOnly),
            (Limits::Sites(sites), Limited::Open { host }) if !sites.iter().any(|s| s == host) => {
                Err(LimitRefusal::Site {
                    host: host.to_owned(),
                })
            }
            (Limits::Sites(_), _) => Ok(()),
        }
    }

    fn log(&self, call: &Call<'_>) {
        self.logged.lock().unwrap().push(Logged {
            tool: call.tool.to_owned(),
            arguments: call.arguments.clone(),
            result: call.result,
            picture: call.picture.is_some(),
        });
    }

    fn recording(&self) -> Option<&Recording> {
        Some(&self.recording)
    }

    fn workflows(&self) -> Option<&dyn Workflows> {
        self.store.as_ref().map(|s| s as &dyn Workflows)
    }

    fn settle(&self) -> Settle {
        self.settle
    }
}
