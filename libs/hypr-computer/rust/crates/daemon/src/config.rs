//! The user's settings, in `$XDG_CONFIG_HOME/hypr-computer/config.toml`
//! (`domain::paths::config_file`), read when the daemon starts:
//!
//! ```toml
//! desktop_input = true # FORK PATCH: #2: agents may use the user's real mouse and keyboard
//! screenshot_after_actions = true # FORK PATCH: #5: actions end with a screenshot
//!
//! [log]
//! days = 3             # how long the action log is kept
//! screenshots = false  # whether the pictures agents get are kept with it
//!
//! [agent_names]        # FORK PATCH: #8: the agent that runs in each folder
//! "/absolute/folder" = "Agent name"
//! ```
//!
//! A setting that is missing, or wrong, keeps its default; a wrong one is
//! said in the daemon's output.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use toml::{Table, Value};
use tracing::warn;

/// The settings in `[log]`.
const KNOWN: &[&str] = &["days", "screenshots"];

/// What the user set, or the defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// How many days an ended session's log is kept.
    pub days: u64,
    /// Whether the pictures agents get are saved with the log.
    pub screenshots: bool,
    /// FORK PATCH: #2: whether the `desktop_input` tool, which moves the
    /// user's real mouse and keyboard, is on. Off unless they set it.
    pub desktop_input: bool,
    /// FORK PATCH: #5: whether an input call that doesn't say `screenshot`
    /// ends with one.
    pub screenshot_after_actions: bool,
    /// FORK PATCH: #8: the folders and agent names of `[agent_names]`;
    /// `None` without that table, and agents are then named as they say.
    pub agent_names: Option<Vec<(PathBuf, String)>>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            days: 3,
            screenshots: false,
            desktop_input: false,
            screenshot_after_actions: false,
            agent_names: None,
        }
    }
}

impl Settings {
    /// The settings in `file`; the defaults if there is none.
    pub fn read(file: &Path) -> Self {
        let text = match fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(e) => return Self::defaults_because(file, &e.to_string()),
        };
        match text.parse::<Table>() {
            Ok(table) => Self::from_table(file, &table),
            Err(e) => Self::defaults_because(file, &e.to_string()),
        }
    }

    fn from_table(file: &Path, table: &Table) -> Self {
        let mut settings = Self::default();
        // FORK PATCH: #2: only a plain `true` turns it on.
        if let Some(input) = table.get("desktop_input") {
            match input.as_bool() {
                Some(input) => settings.desktop_input = input,
                None => warn!(
                    "{}: desktop_input must be true or false, not {input}; it stays off",
                    file.display()
                ),
            }
        }
        // FORK PATCH: #5
        if let Some(shot) = table.get("screenshot_after_actions") {
            match shot.as_bool() {
                Some(shot) => settings.screenshot_after_actions = shot,
                None => warn!(
                    "{}: screenshot_after_actions must be true or false, not {shot}; it stays off",
                    file.display()
                ),
            }
        }
        // FORK PATCH: #8
        if let Some(names) = table.get("agent_names") {
            settings.agent_names = Some(agent_names(file, names));
        }
        let log = table.get("log").and_then(Value::as_table);
        if table.get("log").is_some() && log.is_none() {
            warn!("{}: `log` must be a [log] table", file.display());
        }
        for key in log.into_iter().flat_map(Table::keys) {
            if !KNOWN.contains(&key.as_str()) {
                warn!(
                    "{}: [log] has no setting {key:?}; it has {}",
                    file.display(),
                    KNOWN.join(", ")
                );
            }
        }
        if let Some(days) = log.and_then(|log| log.get("days")) {
            match days.as_integer().and_then(|d| u64::try_from(d).ok()) {
                Some(days) => settings.days = days,
                None => warn!(
                    "{}: [log] days must be a whole number of days, 0 or more, not {days}; \
                     keeping logs {} days",
                    file.display(),
                    settings.days
                ),
            }
        }
        if let Some(screenshots) = log.and_then(|log| log.get("screenshots")) {
            match screenshots.as_bool() {
                Some(screenshots) => settings.screenshots = screenshots,
                None => warn!(
                    "{}: [log] screenshots must be true or false, not {screenshots}; \
                     screenshots aren't saved",
                    file.display()
                ),
            }
        }
        settings
    }

    fn defaults_because(file: &Path, why: &str) -> Self {
        warn!("can't read {}, so the defaults hold: {why}", file.display());
        Self::default()
    }
}

/// FORK PATCH: #8: the usable entries of `[agent_names]`.
fn agent_names(file: &Path, names: &Value) -> Vec<(PathBuf, String)> {
    let Some(names) = names.as_table() else {
        warn!(
            "{}: `agent_names` must be an [agent_names] table",
            file.display()
        );
        return Vec::new();
    };
    names
        .iter()
        .filter_map(|(folder, name)| {
            let name = name.as_str().and_then(domain::view::label);
            match name {
                Some(name) if Path::new(folder).is_absolute() => Some((PathBuf::from(folder), name)),
                _ => {
                    warn!(
                        "{}: [agent_names] needs an absolute folder and a name; skipping {folder:?}",
                        file.display()
                    );
                    None
                }
            }
        })
        .collect()
}
