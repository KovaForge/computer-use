//! Which app a window on the screen belongs to, for the user's app limits:
//! the program `launch_app` started, or the browser `open_url` did, when
//! that very process made the window. A window any other process made, a
//! child of one of those included, is the app its own program is, by file
//! name: an allowed app that starts another program doesn't make it allowed.
//! So under an app limit, a launcher script that starts the real program as
//! a child (without `exec`) gets its windows refused: the limit fails closed.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

/// The processes started on a screen: for each pid, the app it was started
/// as and when it started, so a pid that comes back as another process's
/// isn't taken for the app.
#[derive(Default)]
pub(crate) struct Apps(Mutex<HashMap<u32, (String, u64)>>);

impl Apps {
    /// Process `pid` was started as app `name`.
    pub(crate) fn started(&self, pid: u32, name: &str) {
        let Some(since) = start_time(pid) else {
            return;
        };
        if let Ok(mut apps) = self.0.lock() {
            apps.retain(|pid, (_, since)| start_time(*pid) == Some(*since));
            apps.insert(pid, (name.to_owned(), since));
        }
    }

    /// The app process `pid` is: the one it was started as, or else the
    /// file name of the program it runs.
    pub(crate) fn of(&self, pid: u32) -> Option<String> {
        let start = start_time(pid)?;
        let started = self.0.lock().ok()?.get(&pid).cloned();
        match started {
            Some((name, since)) if since == start => Some(name),
            _ => program(pid),
        }
    }
}

/// The file name of the program process `pid` runs.
fn program(pid: u32) -> Option<String> {
    let exe = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let name = exe.file_name()?.to_string_lossy().into_owned();
    // A program whose file was replaced or deleted since it started.
    Some(name.strip_suffix(" (deleted)").unwrap_or(&name).to_owned())
}

/// When process `pid` started, in clock ticks since boot: with its pid, what
/// tells it from a process that gets the same pid later.
pub fn start_time(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name, in parentheses, may itself hold spaces and parentheses.
    let (_, after) = stat.rsplit_once(')')?;
    after.split_whitespace().nth(19)?.parse().ok()
}

/// The app name of `program`, as launch_app gives it: its file name.
pub(crate) fn name_of(program: &str) -> String {
    Path::new(program).file_name().map_or_else(
        || program.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}
