//! Shared private-folder helpers for on-disk stores (`profiles` and `workflows`).

use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

/// Mode for every private store folder: user only.
pub(crate) const PRIVATE_DIR: u32 = 0o700;

/// Whether `path` is a real directory (not a symlink).
pub(crate) fn is_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Ensures `dir` exists and has mode `0700`.
pub(crate) fn private_folder(dir: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(PRIVATE_DIR).create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    if fs::metadata(dir)?.permissions().mode() & 0o7777 != PRIVATE_DIR {
        fs::set_permissions(dir, Permissions::from_mode(PRIVATE_DIR))?;
    }
    Ok(())
}

/// Ensures `dir` and its parent exist with mode `0700`.
pub(crate) fn ensure_private_dirs<E>(
    dir: &Path,
    err: impl Fn(&Path, &io::Error) -> E,
) -> Result<(), E> {
    let data = dir.parent().unwrap_or(dir);
    if let Some(above) = data.parent() {
        fs::create_dir_all(above).map_err(|e| err(above, &e))?;
    }
    for d in [data, dir] {
        private_folder(d).map_err(|e| err(d, &e))?;
    }
    Ok(())
}

/// Lists sorted real subdirectories of `dir` whose names `parse` accepts.
pub(crate) fn list_folders<T, E>(
    dir: &Path,
    parse: impl Fn(&str) -> Option<T>,
    err: impl Fn(&Path, &io::Error) -> E,
) -> Result<Vec<T>, E>
where
    T: Ord,
{
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(err(dir, &e)),
    };
    let mut names: Vec<T> = entries
        .flatten()
        .filter_map(|entry| {
            let name = parse(entry.file_name().to_str()?)?;
            is_folder(&entry.path()).then_some(name)
        })
        .collect();
    names.sort();
    Ok(names)
}
