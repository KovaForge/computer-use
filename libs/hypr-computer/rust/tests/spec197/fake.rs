//! A fake session for driving `tools::Registry` directly: it keeps its
//! workflows in a folder on disk, through `adapters::workflows::WorkflowStore`
//! (or has no store), and says so through `Admit::workflows`, as the daemon's
//! `Gate` does. It has no screen worth the name: `forget_workflow` never
//! looks at one.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use adapters::workflows::WorkflowStore;
use ports::{BoxFuture, Png, Screen, ScreenError};
use serde_json::{Map, Value};
use tools::{Admit, Call, CallError, Outcome, Refusal, Registry, ToolOutput};

/// A screen that does nothing.
struct NoScreen;

impl Screen for NoScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async { Err(ScreenError("no screen".to_owned())) })
    }

    fn act(&self, _action: ports::Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Err(ScreenError("no screen".to_owned())) })
    }

    fn launch(
        &self,
        _app: ports::AppCommand,
    ) -> BoxFuture<'_, Result<ports::Launched, ScreenError>> {
        Box::pin(async { Err(ScreenError("no screen".to_owned())) })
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

/// One action log record: the tool, its arguments, how it ended.
#[derive(Clone, Debug, PartialEq)]
pub struct Logged {
    pub tool: String,
    pub arguments: Option<Map<String, Value>>,
    pub result: Outcome,
}

/// One session, with the folder its workflows are in.
pub struct Session {
    /// The store's folder (the `workflows/` of the spec).
    pub dir: PathBuf,
    store: Option<WorkflowStore>,
    admission: Mutex<Admission>,
    log: Mutex<Vec<Logged>>,
    screen: Arc<NoScreen>,
    _keep: Option<tempfile::TempDir>,
}

impl Session {
    /// A session with a store on a new, empty temporary folder.
    pub fn new() -> Self {
        let keep = tempfile::tempdir().expect("a temporary folder");
        let dir = keep.path().join("workflows");
        std::fs::create_dir(&dir).expect("the store's folder");
        Self {
            store: Some(WorkflowStore::new(dir.clone())),
            dir,
            admission: Mutex::new(Admission::Let),
            log: Mutex::new(Vec::new()),
            screen: Arc::new(NoScreen),
            _keep: Some(keep),
        }
    }

    /// A session with nowhere to keep workflows.
    pub fn without_store() -> Self {
        Self {
            dir: PathBuf::from("/nonexistent/workflows"),
            store: None,
            admission: Mutex::new(Admission::Let),
            log: Mutex::new(Vec::new()),
            screen: Arc::new(NoScreen),
            _keep: None,
        }
    }

    pub fn set_admission(&self, admission: Admission) {
        *self.admission.lock().unwrap() = admission;
    }

    /// Every action log record so far.
    pub fn logged(&self) -> Vec<Logged> {
        self.log.lock().unwrap().clone()
    }

    /// Workflow `name`'s folder.
    pub fn folder(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Makes workflow `name` on disk: `workflow.json` and the given files.
    pub fn make(&self, name: &str, files: &[(&str, &[u8])]) {
        let folder = self.folder(name);
        std::fs::create_dir(&folder).expect("the workflow's folder");
        for (file, bytes) in files {
            std::fs::write(folder.join(file), bytes).expect("a workflow file");
        }
    }

    /// Calls `tool` with `args` (a JSON object) through the guard.
    pub async fn call(&self, tool: &str, args: Value) -> Result<ToolOutput, CallError> {
        let args: Map<String, Value> = args.as_object().cloned().expect("an object");
        Registry::builtin().call(self, tool, args).await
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
        self.log.lock().unwrap().push(Logged {
            tool: call.tool.to_owned(),
            arguments: call.arguments.clone(),
            result: call.result,
        });
    }

    fn workflows(&self) -> Option<&dyn ports::Workflows> {
        self.store.as_ref().map(|s| s as &dyn ports::Workflows)
    }
}

/// The names of the entries of `dir`, sorted.
pub fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("the store's folder")
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}
