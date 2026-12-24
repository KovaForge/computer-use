//! Reading systemd unit files as systemd does, for what the tests need:
//! sections, `Key=value` lines (a key may repeat), comments, and the
//! specifiers `%h`, `%t` and `%%`.

use std::fs;
use std::path::{Path, PathBuf};

pub struct Unit {
    pub path: PathBuf,
    /// Each line's section, key and value, in order.
    lines: Vec<(String, String, String)>,
}

impl Unit {
    #[track_caller]
    pub fn read(path: &Path) -> Unit {
        let text = fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("can't read the unit {}: {e}", path.display()));
        let mut section = String::new();
        let mut lines = Vec::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.to_owned();
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                panic!("{}: not a Key=value line: {raw}", path.display());
            };
            lines.push((
                section.clone(),
                key.trim().to_owned(),
                value.trim().to_owned(),
            ));
        }
        Unit {
            path: path.to_path_buf(),
            lines,
        }
    }

    pub fn has_section(&self, section: &str) -> bool {
        // An empty section has no lines; look at the file for its header.
        fs::read_to_string(&self.path)
            .unwrap()
            .lines()
            .any(|l| l.trim() == format!("[{section}]"))
    }

    /// Every value given to `key` in `section`, an empty one resetting the
    /// list, as systemd reads list settings.
    pub fn values(&self, section: &str, key: &str) -> Vec<String> {
        let mut values = Vec::new();
        for (s, k, v) in &self.lines {
            if s == section && k == key {
                if v.is_empty() {
                    values.clear();
                } else {
                    values.push(v.clone());
                }
            }
        }
        values
    }

    /// The last value given to `key` in `section`, as systemd reads a
    /// single setting.
    pub fn value(&self, section: &str, key: &str) -> Option<String> {
        self.lines
            .iter()
            .rev()
            .find(|(s, k, _)| s == section && k == key)
            .map(|(_, _, v)| v.clone())
    }

    /// The unit's file name, e.g. `hypr-computer.socket`.
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }
}

/// `value` with the specifiers a user unit may use here replaced: `%h` the
/// home, `%t` the runtime dir, `%%` a percent sign. Any other fails the test,
/// since the test can't play systemd's part for it.
#[track_caller]
pub fn expand(value: &str, home: &Path, runtime_dir: &Path) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('h') => out.push_str(&home.to_string_lossy()),
            Some('t') => out.push_str(&runtime_dir.to_string_lossy()),
            Some('%') => out.push('%'),
            other => panic!(
                "the specifier %{} in {value:?} isn't one these tests know (%h, %t, %%)",
                other.map(String::from).unwrap_or_default()
            ),
        }
    }
    out
}
