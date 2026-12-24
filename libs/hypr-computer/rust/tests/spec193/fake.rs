//! A fake session and screen for driving `tools::Registry` directly: the
//! session owns a `tools::Recording` and says so through `Admit::recording`,
//! as the daemon's `Gate` does.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ports::{
    Action, AppCommand, BoxFuture, Launched, OpenedPage, Png, Screen, ScreenError, WebPage,
};
use serde_json::{Map, Value};
use tools::{Admit, Call, Recording, Refusal, Registry, ToolOutput};

/// The fake screen's size: a session's.
pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 800;

/// A click at this `x` fails on the fake screen.
pub const FAILING_X: u32 = 1111;

/// Pixel (`x`, `y`) of the screen after `frame` actions, as RGBA: unique on
/// the screen, and different in every one of four frames running.
pub fn pixel(x: u32, y: u32, frame: u32) -> [u8; 4] {
    let high = (x >> 8) | ((y >> 8) << 3) | ((frame % 4) << 6);
    [x as u8, y as u8, high as u8, 255]
}

/// The whole screen after `frame` actions, as RGBA.
pub fn screen_rgba(frame: u32) -> Vec<u8> {
    (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).flat_map(move |x| pixel(x, y, frame)))
        .collect()
}

/// That screen as the PNG a real one gives: 8-bit RGB, no alpha.
fn screen_png(frame: u32) -> Vec<u8> {
    let rgb: Vec<u8> = screen_rgba(frame)
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|[r, g, b, _]| [*r, *g, *b])
        .collect();
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, WIDTH, HEIGHT);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&rgb).unwrap();
    writer.finish().unwrap();
    png
}

/// A screen whose picture changes with every action it is given.
pub struct FakeScreen {
    /// How many actions it has done: the frame it shows.
    frame: AtomicU32,
    /// The four frames' PNGs, made once.
    pngs: Vec<Vec<u8>>,
    /// The user stops the call in progress: `end_call` says so.
    stop_at_end: AtomicBool,
}

impl FakeScreen {
    fn new() -> Self {
        Self {
            frame: AtomicU32::new(0),
            pngs: (0..4).map(screen_png).collect(),
            stop_at_end: AtomicBool::new(false),
        }
    }

    /// How many actions it has done.
    pub fn frame(&self) -> u32 {
        self.frame.load(Ordering::SeqCst)
    }
}

impl Screen for FakeScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        let png = self.pngs[(self.frame() % 4) as usize].clone();
        Box::pin(async move { Ok(Png(png)) })
    }

    fn act(&self, action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async move {
            if let Action::Click { at, .. } = action
                && at.x == FAILING_X
            {
                return Err(ScreenError("that click fails".to_owned()));
            }
            self.frame.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }

    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async move {
            self.frame.fetch_add(1, Ordering::SeqCst);
            Ok(Launched::Window { pid: 4242 })
        })
    }

    fn open_page(&self, page: WebPage) -> BoxFuture<'_, Result<OpenedPage, ScreenError>> {
        Box::pin(async move {
            self.frame.fetch_add(1, Ordering::SeqCst);
            Ok(OpenedPage {
                url: page.url,
                title: "Page".to_owned(),
                loaded: true,
            })
        })
    }

    fn end_call(&self) -> BoxFuture<'_, Option<String>> {
        let stopped = self.stop_at_end.load(Ordering::SeqCst);
        Box::pin(async move { stopped.then(|| "The user stopped you.".to_owned()) })
    }
}

/// How the fake session answers a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Let,
    /// Refused, not by the user's stop.
    Refuse,
    /// Refused by the user's stop.
    Stop,
}

/// One session: its screen, its recording and its action log's tools.
pub struct Session {
    pub screen: Arc<FakeScreen>,
    pub recording: Recording,
    admission: Mutex<Admission>,
    /// The tool of each action log record, in order.
    logged: Mutex<Vec<String>>,
}

impl Session {
    pub fn new() -> Self {
        Self {
            screen: Arc::new(FakeScreen::new()),
            recording: Recording::new(),
            admission: Mutex::new(Admission::Let),
            logged: Mutex::new(Vec::new()),
        }
    }

    pub fn set_admission(&self, admission: Admission) {
        *self.admission.lock().unwrap() = admission;
    }

    /// Whether `end_call` says the user stopped the call.
    pub fn set_stop_at_end(&self, stop: bool) {
        self.screen.stop_at_end.store(stop, Ordering::SeqCst);
    }

    /// The tool of each action log record so far.
    pub fn logged(&self) -> Vec<String> {
        self.logged.lock().unwrap().clone()
    }

    /// Calls `tool` with `args` (a JSON object) through the guard.
    pub async fn call(&self, tool: &str, args: Value) -> Result<ToolOutput, tools::CallError> {
        let args: Map<String, Value> = args.as_object().cloned().expect("an object");
        Registry::builtin().call(self, tool, args).await
    }

    /// Calls `tool`, which must work.
    pub async fn ok(&self, tool: &str, args: Value) {
        let out = self.call(tool, args.clone()).await;
        assert!(
            matches!(&out, Ok(out) if !out.is_error),
            "{tool} {args} must work: {out:?}"
        );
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
        let admission = *self.admission.lock().unwrap();
        let screen = self.screen.clone() as Arc<dyn Screen>;
        Box::pin(async move {
            match admission {
                Admission::Let => Ok(screen),
                Admission::Refuse => Err(Refusal {
                    why: "not now".to_owned(),
                    stopped: false,
                }),
                Admission::Stop => Err(Refusal {
                    why: "The user stopped you.".to_owned(),
                    stopped: true,
                }),
            }
        })
    }

    fn log(&self, call: &Call<'_>) {
        self.logged.lock().unwrap().push(call.tool.to_owned());
    }

    fn recording(&self) -> Option<&Recording> {
        Some(&self.recording)
    }
}
