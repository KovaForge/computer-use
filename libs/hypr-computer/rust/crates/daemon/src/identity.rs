//! FORK PATCH: #8: who is calling, and what they are testing. An agent is
//! named by the folder its shim runs in (`[agent_names]`), never by anything
//! it says about itself. It is a label for the user, not authentication: a
//! program of the same user can start the shim in any folder.

use std::fs;
use std::path::{Path, PathBuf};

use domain::view::label;
use serde_json::{Map, Value};

/// The folders the user named, and the shim that counts.
pub struct AgentNames {
    folders: Vec<(PathBuf, String)>,
    shim: PathBuf,
}

/// Who a connection is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    /// No `[agent_names]`: the name the client gives.
    AsItSays,
    /// The installed shim, in a folder the user named.
    Known(String),
    /// Anything else.
    Unknown,
}

impl Caller {
    /// The name to show for a client that calls itself `client`.
    pub fn name(&self, client: &str) -> String {
        match self {
            Caller::AsItSays => client.to_owned(),
            Caller::Known(name) => name.clone(),
            Caller::Unknown => format!(
                "Unknown program ({})",
                label(client).unwrap_or_else(|| "unnamed".to_owned())
            ),
        }
    }
}

impl AgentNames {
    pub fn new(folders: Vec<(PathBuf, String)>, shim: PathBuf) -> Self {
        Self { folders, shim }
    }

    /// The caller behind the socket peer `pid`.
    pub fn caller(&self, pid: Option<i32>) -> Caller {
        pid.and_then(|pid| self.folder_name(pid))
            .map_or(Caller::Unknown, Caller::Known)
    }

    fn folder_name(&self, pid: i32) -> Option<String> {
        let process = Path::new("/proc").join(pid.to_string());
        let program = fs::canonicalize(process.join("exe")).ok()?;
        if program != fs::canonicalize(&self.shim).ok()? {
            return None;
        }
        let cwd = fs::canonicalize(process.join("cwd")).ok()?;
        self.folders
            .iter()
            .find(|(folder, _)| fs::canonicalize(folder).is_ok_and(|f| f == cwd))
            .map(|(_, name)| name.clone())
    }
}

/// The one git repository that a `launch_app` call's absolute paths are in;
/// `None` if they are in none, or in more than one. `home` itself doesn't
/// count: a repository there holds settings, not a project.
pub fn project_of(args: &Map<String, Value>, home: Option<&Path>) -> Option<String> {
    let home = home.and_then(|home| fs::canonicalize(home).ok());
    let others = args.get("args").and_then(Value::as_array);
    let mut found: Vec<String> = args
        .get("app")
        .into_iter()
        .chain(others.into_iter().flatten())
        .filter_map(Value::as_str)
        .map(|word| match word.split_once('=') {
            Some((flag, value)) if flag.starts_with('-') => value,
            _ => word,
        })
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .filter_map(|path| repository(&fs::canonicalize(path).ok()?, home.as_deref()))
        .collect();
    found.sort_unstable();
    found.dedup();
    match found.as_slice() {
        [one] => label(one),
        _ => None,
    }
}

/// The name of the repository `path` is in: of the main checkout, for a
/// linked worktree.
fn repository(path: &Path, home: Option<&Path>) -> Option<String> {
    let root = path.ancestors().find(|dir| dir.join(".git").exists())?;
    if Some(root) == home {
        return None;
    }
    let main = fs::read_to_string(root.join(".git")).ok().and_then(|link| {
        let dir = link.strip_prefix("gitdir:")?.trim();
        let (main, _) = dir.split_once("/.git/worktrees/")?;
        Some(PathBuf::from(main))
    });
    let name = main.as_deref().unwrap_or(root).file_name()?;
    Some(name.to_string_lossy().into_owned())
}
