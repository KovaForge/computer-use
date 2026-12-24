//! A fake session for driving `tools::Registry` directly: it owns a
//! `tools::Recording` (#193) and a real `adapters::workflows::WorkflowStore`
//! on a temporary folder, as the daemon's `Gate` owns its recording and
//! hands out the daemon's store. Its screen's picture changes with every
//! action, so each reference image differs. A test file includes it beside
//! spec194, as `#[path = "../spec194/fake.rs"] mod fake;`.

// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use adapters::workflows::WorkflowStore;
use domain::limits::{Action as Limited, Refusal as LimitRefusal};
use ports::{
    Action, AppCommand, BoxFuture, Launched, OpenedPage, Png, Screen, ScreenError, WebPage,
    Workflows,
};
use serde_json::{Map, Value};
use tempfile::TempDir;
use tools::{Admit, Call, CallError, Content, Outcome, Recording, Refusal, Registry, ToolOutput};

use crate::spec194::{WORKFLOW_FILE, workflows_dir};

/// The fake screen's size: a session's.
pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 800;

/// Pixel (`x`, `y`) of the screen after `frame` actions, as RGB.
fn pixel(x: u32, y: u32, frame: u32) -> [u8; 3] {
    let high = (x >> 8) | ((y >> 8) << 3) | ((frame % 4) << 6);
    [x as u8, y as u8, high as u8]
}

/// The screen after `frame` actions, as the PNG a real one gives: 8-bit RGB.
fn screen_png(frame: u32) -> Vec<u8> {
    let rgb: Vec<u8> = (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).flat_map(move |x| pixel(x, y, frame)))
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
    frame: AtomicU32,
    pngs: Vec<Vec<u8>>,
}

impl FakeScreen {
    fn new() -> Self {
        Self {
            frame: AtomicU32::new(0),
            pngs: (0..4).map(screen_png).collect(),
        }
    }

    fn frame(&self) -> u32 {
        self.frame.load(Ordering::SeqCst)
    }
}

impl Screen for FakeScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        let png = self.pngs[(self.frame() % 4) as usize].clone();
        Box::pin(async move { Ok(Png(png)) })
    }

    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async move {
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
}

/// One action log record, as the fake keeps it.
#[derive(Clone, Debug, PartialEq)]
pub struct Logged {
    pub tool: String,
    pub arguments: Option<Map<String, Value>>,
    pub result: Outcome,
}

/// One session: its screen, its recording, its store and its action log.
pub struct Session {
    /// Everything the session writes is under here: `data/` is its
    /// `XDG_DATA_HOME`.
    pub root: TempDir,
    pub screen: Arc<FakeScreen>,
    pub recording: Recording,
    store: Option<WorkflowStore>,
    /// The user stopped the agent: every call is refused as stopped.
    stopped: AtomicBool,
    /// Read-only mode: every action the limits are asked about is refused.
    read_only: AtomicBool,
    /// Each action the limits were asked about, as `{:?}`.
    asked: Mutex<Vec<String>>,
    logged: Mutex<Vec<Logged>>,
}

impl Session {
    /// A session whose daemon keeps workflows in `<root>/data`.
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let dir = workflows_dir(Some(root.path().join("data").to_str().unwrap()), None).unwrap();
        Self::with(root, Some(WorkflowStore::new(dir)))
    }

    /// A session whose daemon has nowhere to keep workflows.
    pub fn without_store() -> Self {
        Self::with(tempfile::tempdir().unwrap(), None)
    }

    fn with(root: TempDir, store: Option<WorkflowStore>) -> Self {
        Self {
            root,
            screen: Arc::new(FakeScreen::new()),
            recording: Recording::new(),
            store,
            stopped: AtomicBool::new(false),
            read_only: AtomicBool::new(false),
            asked: Mutex::new(Vec::new()),
            logged: Mutex::new(Vec::new()),
        }
    }

    /// The store's folder: `<root>/data/hypr-computer/workflows`.
    pub fn dir(&self) -> PathBuf {
        workflows_dir(Some(self.root.path().join("data").to_str().unwrap()), None).unwrap()
    }

    /// Workflow `name`'s folder.
    pub fn folder(&self, name: &str) -> PathBuf {
        self.dir().join(name)
    }

    /// Workflow `name`'s `workflow.json`, parsed.
    pub fn document(&self, name: &str) -> Value {
        let path = self.folder(name).join(WORKFLOW_FILE);
        let bytes = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        serde_json::from_slice(&bytes).unwrap()
    }

    /// The names of the entries in workflow `name`'s folder, sorted.
    pub fn files(&self, name: &str) -> Vec<String> {
        entries(&self.folder(name))
    }

    /// The names of the entries in the store's folder, sorted, hidden ones too.
    pub fn entries(&self) -> Vec<String> {
        entries(&self.dir())
    }

    pub fn set_stopped(&self, stopped: bool) {
        self.stopped.store(stopped, Ordering::SeqCst);
    }

    pub fn set_read_only(&self, read_only: bool) {
        self.read_only.store(read_only, Ordering::SeqCst);
    }

    /// Each action the limits were asked about so far.
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    /// The action log so far.
    pub fn logged(&self) -> Vec<Logged> {
        self.logged.lock().unwrap().clone()
    }

    /// The last action log record of `tool`.
    pub fn last_logged(&self, tool: &str) -> Logged {
        self.logged()
            .into_iter()
            .rev()
            .find(|l| l.tool == tool)
            .unwrap_or_else(|| panic!("no {tool} in the log: {:?}", self.logged()))
    }

    /// Calls `tool` with `args` (a JSON object) through the guard.
    pub async fn call(&self, tool: &str, args: Value) -> Result<ToolOutput, CallError> {
        let args: Map<String, Value> = args.as_object().cloned().expect("an object");
        Registry::builtin().call(self, tool, args).await
    }

    /// Calls `tool`, which must work.
    pub async fn ok(&self, tool: &str, args: Value) -> ToolOutput {
        let out = self.call(tool, args.clone()).await;
        match out {
            Ok(out) if !out.is_error => out,
            other => panic!("{tool} {args} must work: {other:?}"),
        }
    }

    /// `save_workflow` with `args`, which must work; its text.
    pub async fn save(&self, args: Value) -> String {
        text(&self.ok("save_workflow", args).await)
    }

    /// `save_workflow` with `args`, which must be refused as bad arguments;
    /// the text after `invalid arguments: `.
    pub async fn invalid(&self, args: Value) -> String {
        match self.call("save_workflow", args.clone()).await {
            Err(CallError::InvalidArguments(why)) => why,
            other => panic!("save_workflow {args} must be bad arguments: {other:?}"),
        }
    }

    /// `save_workflow` with `args`, which must fail as a call; its text.
    pub async fn failed(&self, args: Value) -> String {
        match self.call("save_workflow", args.clone()).await {
            Ok(out) if out.is_error => text(&out),
            other => panic!("save_workflow {args} must fail: {other:?}"),
        }
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

/// Every text of a tool's result, joined by newlines.
pub fn text(out: &ToolOutput) -> String {
    out.content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.as_str()),
            Content::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The names of the entries in `dir`, sorted; none if it doesn't exist.
pub fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

impl Admit for Session {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        Box::pin(async move { self.admit_call().await.map_err(|r| r.why) })
    }

    fn admit_call(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, Refusal>> {
        let stopped = self.stopped.load(Ordering::SeqCst);
        let screen = self.screen.clone() as Arc<dyn Screen>;
        Box::pin(async move {
            if stopped {
                return Err(Refusal {
                    why: "The user stopped you.".to_owned(),
                    stopped: true,
                });
            }
            Ok(screen)
        })
    }

    fn allows(&self, action: Limited<'_>) -> Result<(), LimitRefusal> {
        self.asked.lock().unwrap().push(format!("{action:?}"));
        if self.read_only.load(Ordering::SeqCst) {
            return Err(LimitRefusal::ReadOnly);
        }
        Ok(())
    }

    fn log(&self, call: &Call<'_>) {
        self.logged.lock().unwrap().push(Logged {
            tool: call.tool.to_owned(),
            arguments: call.arguments.clone(),
            result: call.result,
        });
    }

    fn recording(&self) -> Option<&Recording> {
        Some(&self.recording)
    }

    fn workflows(&self) -> Option<&dyn Workflows> {
        self.store.as_ref().map(|s| s as &dyn Workflows)
    }
}

/// The files under `root` whose bytes hold `needle`, not following links.
pub fn files_holding(root: &Path, needle: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(meta) = fs::symlink_metadata(root) else {
        return found;
    };
    if meta.is_dir() {
        for entry in fs::read_dir(root).into_iter().flatten().flatten() {
            found.extend(files_holding(&entry.path(), needle));
        }
    } else if meta.is_file()
        && fs::read(root).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
    {
        found.push(root.to_path_buf());
    }
    found
}
