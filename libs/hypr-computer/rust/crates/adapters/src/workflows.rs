//! The saved workflows on disk: one folder each, named by its
//! `WorkflowName`, in `domain::paths::workflows_dir`, holding its files.
//! Every folder is open to the user only (0700), and every file too (0600),
//! whatever the umask. Only a real folder with a valid name is a workflow: a
//! link, a file or a hidden entry is not, and nothing here reads, lists or
//! deletes it.
//!
//! A save writes the new folder beside the old one, as the hidden
//! `.<name>.new`, then swaps it in, so the workflow is the old one or the
//! new one, never a mix, and none of the old one's files is left. Saves and
//! forgets, and the reads of this store, are serialised. Nothing is deleted
//! on a timer.

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use domain::workflows::WorkflowName;
use ports::{WorkflowStoreError, Workflows};

use crate::store::{PRIVATE_DIR, ensure_private_dirs, is_folder, list_folders};

const PRIVATE_FILE: u32 = 0o600;

/// The folder that holds the workflows.
#[derive(Debug)]
pub struct WorkflowStore {
    dir: PathBuf,
    /// Held by every save, forget and read, so they happen one at a time.
    lock: Mutex<()>,
}

impl WorkflowStore {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            lock: Mutex::new(()),
        }
    }

    /// The folder of workflow `name`, whether or not it exists.
    fn folder(&self, name: &WorkflowName) -> PathBuf {
        self.dir.join(name.as_str())
    }

    /// A hidden folder beside workflow `name`'s, for a save or a forget in
    /// progress.
    fn aside(&self, name: &WorkflowName, what: &str) -> PathBuf {
        self.dir.join(format!(".{name}.{what}"))
    }

    fn serialised(&self) -> MutexGuard<'_, ()> {
        // The lock guards no data: a panic while holding it leaves nothing
        // half-changed in memory.
        self.lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes the store's folder and the one above it, open to the user only.
    fn make_dirs(&self) -> Result<(), WorkflowStoreError> {
        ensure_private_dirs(&self.dir, io_error)
    }

    /// Writes `files` into a new folder `at`, 0700, each file 0600.
    fn write_folder(at: &Path, files: &[(String, Vec<u8>)]) -> Result<(), WorkflowStoreError> {
        DirBuilder::new()
            .mode(PRIVATE_DIR)
            .create(at)
            .map_err(|e| io_error(at, &e))?;
        // The mode asked for is narrowed by the umask; make it exact.
        fs::set_permissions(at, Permissions::from_mode(PRIVATE_DIR))
            .map_err(|e| io_error(at, &e))?;
        for (file, bytes) in files {
            let path = at.join(file);
            write_file(&path, bytes).map_err(|e| io_error(&path, &e))?;
        }
        sync_dir(at).map_err(|e| io_error(at, &e))
    }
}

impl Workflows for WorkflowStore {
    fn names(&self) -> Result<Vec<WorkflowName>, WorkflowStoreError> {
        let _serialised = self.serialised();
        list_folders(&self.dir, |s| WorkflowName::parse(s).ok(), io_error)
    }

    fn read(&self, name: &WorkflowName, file: &str) -> Result<Option<Vec<u8>>, WorkflowStoreError> {
        let _serialised = self.serialised();
        let folder = self.folder(name);
        if !plain(file) || !is_folder(&folder) {
            return Ok(None);
        }
        let path = folder.join(file);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(&path, &e)),
        }
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_error(&path, &e)),
        }
    }

    fn save(
        &self,
        name: &WorkflowName,
        files: Vec<(String, Vec<u8>)>,
    ) -> Result<bool, WorkflowStoreError> {
        for (i, (file, _)) in files.iter().enumerate() {
            if !plain(file) {
                return Err(WorkflowStoreError(format!(
                    "{file:?} is not a plain file name"
                )));
            }
            if files.iter().take(i).any(|(other, _)| other == file) {
                return Err(WorkflowStoreError(format!("{file:?} is given twice")));
            }
        }
        let _serialised = self.serialised();
        self.make_dirs()?;
        let folder = self.folder(name);
        let existed = match fs::symlink_metadata(&folder) {
            Ok(meta) if meta.is_dir() => true,
            Ok(_) => {
                return Err(WorkflowStoreError(format!(
                    "{} is in the way: it is not a folder",
                    folder.display()
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(io_error(&folder, &e)),
        };
        let new = self.aside(name, "new");
        let old = self.aside(name, "old");
        // Left by a save or a forget that didn't finish.
        for leftover in [&new, &old] {
            remove_entry(leftover).map_err(|e| io_error(leftover, &e))?;
        }
        if let Err(e) = Self::write_folder(&new, &files) {
            let _ = remove_entry(&new);
            return Err(e);
        }
        if existed && let Err(e) = fs::rename(&folder, &old) {
            let _ = remove_entry(&new);
            return Err(io_error(&folder, &e));
        }
        if let Err(e) = fs::rename(&new, &folder) {
            // Put the old one back, so a refused save leaves it as it was.
            if existed {
                let _ = fs::rename(&old, &folder);
            }
            let _ = remove_entry(&new);
            return Err(io_error(&folder, &e));
        }
        let _ = sync_dir(&self.dir);
        if existed {
            remove_entry(&old).map_err(|e| io_error(&old, &e))?;
        }
        Ok(existed)
    }

    fn forget(&self, name: &WorkflowName) -> Result<bool, WorkflowStoreError> {
        let _serialised = self.serialised();
        let folder = self.folder(name);
        if !is_folder(&folder) {
            return Ok(false);
        }
        // Out of sight first, so it is whole or gone, never half.
        let gone = self.aside(name, "old");
        remove_entry(&gone).map_err(|e| io_error(&gone, &e))?;
        fs::rename(&folder, &gone).map_err(|e| io_error(&folder, &e))?;
        let _ = sync_dir(&self.dir);
        fs::remove_dir_all(&gone).map_err(|e| io_error(&gone, &e))?;
        Ok(true)
    }
}

/// Whether `file` is a plain, visible file name.
fn plain(file: &str) -> bool {
    !file.is_empty() && !file.starts_with('.') && !file.contains(['/', '\0'])
}

/// Removes whatever is at `path`, if anything: a folder with all it holds,
/// or a file or a link (not what it points to).
fn remove_entry(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Writes a new file at `path`, 0600, and flushes it to disk.
fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PRIVATE_FILE)
        .open(path)?;
    file.set_permissions(Permissions::from_mode(PRIVATE_FILE))?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Flushes a folder's entries to disk.
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

fn io_error(path: &Path, e: &io::Error) -> WorkflowStoreError {
    WorkflowStoreError(format!("{}: {e}", path.display()))
}
