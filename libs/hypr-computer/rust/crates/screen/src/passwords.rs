//! The browser's own password manager, off: before the agent's browser
//! starts on a profile, the profile's preferences are set so that it neither
//! offers to save passwords nor fills in ones the profile already has (the
//! user may have saved one while signing in by hand).
//!
//! Chromium reads these from `Default/Preferences` when it starts, and
//! writes them back as it ends, so the profile keeps them. A managed policy
//! would be stronger, but Chromium on Linux reads policies only from `/etc`,
//! for every browser on the machine; a profile's own preferences are the
//! agent's browser's alone.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use serde_json::{Map, Value, json};

/// Sets the preferences of the browser profile in `profile` so that its
/// password manager is off, keeping every other preference it has.
pub(crate) fn turn_off(profile: &Path) -> io::Result<()> {
    let dir = profile.join("Default");
    match DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let file = dir.join("Preferences");
    let mut prefs = match fs::read(&file) {
        Ok(text) => match serde_json::from_slice::<Value>(&text) {
            Ok(Value::Object(prefs)) => prefs,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{} isn't a JSON object", file.display()),
                ));
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(e),
    };
    // "Offer to save passwords". Off, Chromium saves none, but it still
    // fills in the ones the profile has.
    prefs.insert("credentials_enable_service".to_owned(), Value::Bool(false));
    // The pages the password manager is off on, saving and filling alike:
    // every page. (The `PasswordManagerBlocklist` policy's preference.)
    let mut group = match prefs.remove("password_manager") {
        Some(Value::Object(group)) => group,
        _ => Map::new(),
    };
    group.insert("password_manager_blocklist".to_owned(), json!(["*"]));
    prefs.insert("password_manager".to_owned(), Value::Object(group));
    // Written whole, then put in place, so the browser never reads half.
    let new = dir.join("Preferences.hypr-computer");
    let mut out = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&new)?;
    out.write_all(&serde_json::to_vec(&Value::Object(prefs))?)?;
    out.sync_all()?;
    fs::rename(&new, &file)
}
