//! Removing the logs kept long enough: a session's log (its `.jsonl` file
//! and the dir of its pictures, named alike) goes once the session has ended
//! and the file was last written more than the kept days ago. Done when the
//! daemon starts and each time an agent connects; a running session's log is
//! never removed, however old, nor are the logs of another daemon still
//! running on the same state dir (with a runtime dir of its own).

use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

use domain::paths::DOWNLOADS_NAME;
use tracing::{info, warn};

use super::ActionLog;

impl ActionLog {
    pub fn sweep(&self) {
        self.sweep_logs();
        self.sweep_downloads();
    }

    fn sweep_logs(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let name = file_name.strip_suffix(".jsonl").unwrap_or(file_name);
            if self.running().contains(name) || self.another_daemons(name) {
                continue;
            }
            // Its age is its `.jsonl` file's, or its own once that is gone.
            let modified = fs::symlink_metadata(self.dir.join(format!("{name}.jsonl")))
                .or_else(|_| fs::symlink_metadata(&path))
                .and_then(|meta| meta.modified());
            let old = modified.is_ok_and(|when| {
                SystemTime::now()
                    .duration_since(when)
                    .is_ok_and(|age| age > self.keep)
            });
            if !old {
                continue;
            }
            let removed = match entry.file_type() {
                Ok(kind) if kind.is_dir() => fs::remove_dir_all(&path),
                _ => fs::remove_file(&path),
            };
            match removed {
                Ok(()) => info!("removed an old log, {file_name}"),
                // Another sweep got there first.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => warn!("can't remove the old log {}: {e}", path.display()),
            }
        }
    }

    fn sweep_downloads(&self) {
        let dir = self.state.join(DOWNLOADS_NAME);
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if self.running().contains(name) || self.another_daemons(name) {
                continue;
            }
            let old = newest_modified(&path).is_some_and(|when| {
                SystemTime::now()
                    .duration_since(when)
                    .is_ok_and(|age| age > self.keep)
            });
            if !old {
                continue;
            }
            let removed = match entry.file_type() {
                Ok(kind) if kind.is_dir() => fs::remove_dir_all(&path),
                _ => fs::remove_file(&path),
            };
            match removed {
                Ok(()) => info!("removed old downloads, {name}"),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => warn!("can't remove old downloads {}: {e}", path.display()),
            }
        }
    }

    /// Whether the log `name` is of another daemon that is still running:
    /// its run (`<start>-<pid>`) has a pid that is alive and isn't this
    /// daemon's (an earlier daemon with this pid has ended: in a pid
    /// namespace each daemon may get the same one). A pid reused since by
    /// another process only keeps the log longer.
    fn another_daemons(&self, name: &str) -> bool {
        let Some((run, _)) = name.split_once(".session-") else {
            return false;
        };
        let pid = run
            .rsplit('-')
            .next()
            .and_then(|pid| pid.parse::<u32>().ok())
            .filter(|&pid| pid != std::process::id());
        run != self.run && pid.is_some_and(|pid| Path::new("/proc").join(pid.to_string()).exists())
    }
}

/// The most recent modification time of `path` itself and, if it is a
/// directory, any direct entry inside it.
fn newest_modified(path: &Path) -> Option<SystemTime> {
    let mut newest = fs::symlink_metadata(path)
        .and_then(|meta| meta.modified())
        .ok();
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            if let Ok(when) = fs::symlink_metadata(entry.path()).and_then(|m| m.modified()) {
                newest = Some(match newest {
                    Some(prev) if prev >= when => prev,
                    _ => when,
                });
            }
        }
    }
    newest
}
