//! A snapshot of everything under a dir, to see what an install changed.

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Dir { mode: u32 },
    File { mode: u32, len: u64, hash: u64 },
    Link { target: PathBuf },
}

/// Every dir, file and symlink under `root` (symlinks not followed), by
/// path relative to `root`.
pub type Tree = BTreeMap<PathBuf, Entry>;

pub fn snapshot(root: &Path) -> Tree {
    let mut tree = Tree::new();
    walk(root, root, &mut tree);
    tree
}

fn walk(root: &Path, dir: &Path, tree: &mut Tree) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        let rel = path.strip_prefix(root).unwrap().to_path_buf();
        let meta = fs::symlink_metadata(&path).unwrap();
        let mode = meta.permissions().mode() & 0o7777;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path).unwrap();
            tree.insert(rel, Entry::Link { target });
        } else if meta.is_dir() {
            tree.insert(rel, Entry::Dir { mode });
            walk(root, &path, tree);
        } else {
            let bytes = fs::read(&path).unwrap();
            let mut h = DefaultHasher::new();
            bytes.hash(&mut h);
            tree.insert(
                rel,
                Entry::File {
                    mode,
                    len: meta.len(),
                    hash: h.finish(),
                },
            );
        }
    }
}

/// What differs between two snapshots, one line per path: `added`,
/// `removed` or `changed`.
pub struct Diff {
    pub added: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub changed: Vec<PathBuf>,
}

pub fn diff(before: &Tree, after: &Tree) -> Diff {
    let mut d = Diff {
        added: Vec::new(),
        removed: Vec::new(),
        changed: Vec::new(),
    };
    for (path, entry) in before {
        match after.get(path) {
            None => d.removed.push(path.clone()),
            Some(e) if e != entry => d.changed.push(path.clone()),
            Some(_) => {}
        }
    }
    for path in after.keys() {
        if !before.contains_key(path) {
            d.added.push(path.clone());
        }
    }
    d
}

impl Diff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }

    /// The paths that were there before and are now gone or different.
    pub fn touched(&self) -> Vec<&PathBuf> {
        self.removed.iter().chain(&self.changed).collect()
    }
}

impl std::fmt::Display for Diff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (what, paths) in [
            ("added", &self.added),
            ("removed", &self.removed),
            ("changed", &self.changed),
        ] {
            for p in paths {
                writeln!(f, "  {what} {}", p.display())?;
            }
        }
        Ok(())
    }
}
