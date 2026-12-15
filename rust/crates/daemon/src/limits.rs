//! The limits the user sets with `hypr-computer allow`, as the daemon goes by
//! them. They live in a file in the runtime dir, which the command writes;
//! the daemon checks its stat metadata on every call/request and only re-reads
//! and re-parses when the file changes.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{PoisonError, RwLock};
use std::time::SystemTime;

use domain::limits::{Action, Allow, Limits, Refusal};
use tracing::warn;

/// The most of the file read; a record is a few lines.
const MAX_RECORD: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

impl FileStamp {
    fn of(meta: &fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }
}

#[derive(Debug)]
struct Cached {
    stamp: FileStamp,
    limits: Limits,
}

/// The limits file, `domain::paths::limits_file`, and the daemon's own
/// browser, which only open_url starts.
#[derive(Debug)]
pub struct LimitsFile {
    path: PathBuf,
    browser: Option<PathBuf>,
    browser_canonical: Option<PathBuf>,
    cache: RwLock<Option<Cached>>,
}

impl LimitsFile {
    /// The limits in `path`; `browser` is the browser the daemon was told to
    /// start, if it was told one.
    pub fn new(path: PathBuf, browser: Option<PathBuf>) -> Self {
        let browser_canonical = browser.as_deref().and_then(|b| fs::canonicalize(b).ok());
        Self {
            path,
            browser,
            browser_canonical,
            cache: RwLock::new(None),
        }
    }

    /// Whether the limits allow `action` now; if not, why. Launching the
    /// daemon's own browser is refused like any browser, whatever its name:
    /// it would skip the proxy.
    pub fn check(&self, action: Action<'_>) -> Result<(), Refusal> {
        if let Action::Launch { program } = action
            && self.is_own_browser(program)
        {
            return Err(Refusal::Browser {
                program: program.rsplit('/').next().unwrap_or(program).to_owned(),
            });
        }
        let now = SystemTime::now();
        self.load(now).check(action, now)
    }

    /// Whether `program`, as launch_app would start it, is the daemon's
    /// browser: the same file, or one of the same name.
    fn is_own_browser(&self, program: &str) -> bool {
        let Some(browser) = &self.browser else {
            return false;
        };
        let same_name = Path::new(program).file_name().is_some()
            && Path::new(program).file_name() == browser.file_name();
        if same_name {
            return true;
        }
        let Some(canonical) = &self.browser_canonical else {
            return false;
        };
        resolve(program)
            .and_then(|found| fs::canonicalize(found).ok())
            .is_some_and(|found| found == *canonical)
    }

    fn clear_cache(&self) {
        *self.cache.write().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The limits as the file has them at `now`. No file: no limits. A file
    /// that can't be read or trusted counts as read-only with no app and no
    /// site allowed, so that a damaged file never lifts a limit the user set.
    pub fn load(&self, now: SystemTime) -> Limits {
        let stat_stamp = match fs::metadata(&self.path) {
            Ok(meta) => FileStamp::of(&meta),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.clear_cache();
                return Limits::none();
            }
            Err(e) => {
                self.clear_cache();
                warn!(
                    "can't read the limits in {} ({e}); agents are read-only until it can be read",
                    self.path.display()
                );
                return nothing(now);
            }
        };
        if let Some(cached) = self
            .cache
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|c| c.stamp == stat_stamp)
        {
            return cached.limits.clone();
        }

        // Open first, then fstat the opened handle so stamp and bytes match
        // atomically (no stat-before-open TOCTOU).
        let read = File::open(&self.path).and_then(|file| {
            let stamp = FileStamp::of(&file.metadata()?);
            let mut text = String::new();
            file.take(MAX_RECORD + 1).read_to_string(&mut text)?;
            Ok((stamp, text))
        });
        match read {
            Ok((stamp, text)) => match Some(&text)
                .filter(|text| text.len() as u64 <= MAX_RECORD)
                .and_then(|text| Limits::from_record(text))
            {
                Some(limits) => {
                    *self.cache.write().unwrap_or_else(PoisonError::into_inner) = Some(Cached {
                        stamp,
                        limits: limits.clone(),
                    });
                    limits
                }
                None => {
                    self.clear_cache();
                    warn!(
                        "the limits in {} are damaged; agents are read-only until the user runs \
                         `hypr-computer allow` again",
                        self.path.display()
                    );
                    nothing(now)
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.clear_cache();
                Limits::none()
            }
            Err(e) => {
                self.clear_cache();
                warn!(
                    "can't read the limits in {} ({e}); agents are read-only until it can be read",
                    self.path.display()
                );
                nothing(now)
            }
        }
    }
}

/// The file `program` names, as starting it would find it: a path as it
/// is, a name on `PATH`.
fn resolve(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return Some(PathBuf::from(program));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// Read-only, no app and no site: the most limits there are.
fn nothing(now: SystemTime) -> Limits {
    Limits::set(
        &Allow {
            apps: Some(BTreeSet::new()),
            sites: Some(BTreeSet::new()),
            read_only: true,
            duration: None,
        },
        now,
    )
}
