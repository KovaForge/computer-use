//! #194: the workflow store on its own: `domain::paths::workflows_dir`,
//! `domain::workflows::WorkflowName`, and `adapters::workflows::WorkflowStore`
//! through the `ports::Workflows` trait: one private folder per workflow,
//! private files, only real folders with valid names counted, a save that
//! replaces a workflow whole, seen whole or not at all. Written from the spec
//! alone; spec194/ says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use adapters::workflows::WorkflowStore;
use domain::workflows::WorkflowName;
use ports::Workflows;
use spec194::{BAD_NAME, DIR_MODE, FILE_MODE, WORKFLOW_FILE, valid_name, workflows_dir};

fn name(name: &str) -> WorkflowName {
    WorkflowName::parse(name).unwrap()
}

/// A store on a fresh folder: `<tmp>/data/hypr-computer/workflows`.
fn store() -> (tempfile::TempDir, PathBuf, WorkflowStore) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data/hypr-computer/workflows");
    let store = WorkflowStore::new(dir.clone());
    (tmp, dir, store)
}

fn files(pairs: &[(&str, &str)]) -> Vec<(String, Vec<u8>)> {
    pairs
        .iter()
        .map(|(n, b)| ((*n).to_owned(), b.as_bytes().to_vec()))
        .collect()
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

#[test]
fn the_daemon_finds_the_store_by_the_rule() {
    let os = |s: &'static str| Some(OsStr::new(s));
    for (xdg, home) in [
        (Some("/d"), Some("/h")),
        (None, Some("/h")),
        (Some(""), Some("/h")),
        (Some("rel"), Some("/h")),
        (None, Some("rel")),
        (None, None),
        (Some("/d"), None),
    ] {
        assert_eq!(
            domain::paths::workflows_dir(xdg.and_then(os), home.and_then(os)),
            workflows_dir(xdg, home),
            "XDG_DATA_HOME {xdg:?}, HOME {home:?}"
        );
    }
}

#[test]
fn a_workflow_name_follows_the_rule() {
    let (long, too_long) = ("x".repeat(64), "x".repeat(65));
    let samples = [
        "a",
        "sign-in",
        "Report_2.v1",
        "",
        ".",
        "..",
        ".hidden",
        "-x",
        "_x",
        "a/b",
        "a b",
        "é",
        "x\n",
        long.as_str(),
        too_long.as_str(),
    ];
    for sample in samples {
        match WorkflowName::parse(sample) {
            Ok(parsed) => {
                assert!(valid_name(sample), "{sample:?} must be refused");
                assert_eq!(parsed.as_str(), sample);
                assert_eq!(parsed.to_string(), sample);
            }
            Err(bad) => {
                assert!(!valid_name(sample), "{sample:?} must be a name");
                assert_eq!(bad.to_string(), BAD_NAME, "it never repeats the string");
            }
        }
    }
    assert!(name("B") != name("b"), "case counts");
    assert!(name("a") < name("b"));
}

#[test]
fn a_save_makes_private_folders_and_files() {
    let (_tmp, dir, store) = store();
    let existed = store
        .save(
            &name("w"),
            files(&[(WORKFLOW_FILE, "{}"), ("step-1.png", "png")]),
        )
        .unwrap();
    assert!(!existed);
    for d in [
        dir.parent().unwrap(),
        dir.as_path(),
        dir.join("w").as_path(),
    ] {
        assert!(d.is_dir());
        assert_eq!(mode(d), DIR_MODE, "{}", d.display());
    }
    for f in [WORKFLOW_FILE, "step-1.png"] {
        assert_eq!(mode(&dir.join("w").join(f)), FILE_MODE, "{f}");
    }
    assert_eq!(entries(&dir.join("w")), ["step-1.png", WORKFLOW_FILE]);
    assert_eq!(fs::read(dir.join("w").join(WORKFLOW_FILE)).unwrap(), b"{}");
}

#[test]
fn a_too_open_store_folder_is_made_private() {
    let (_tmp, dir, store) = store();
    fs::create_dir_all(&dir).unwrap();
    for d in [dir.parent().unwrap(), dir.as_path()] {
        fs::set_permissions(d, fs::Permissions::from_mode(0o755)).unwrap();
    }
    store
        .save(&name("w"), files(&[(WORKFLOW_FILE, "{}")]))
        .unwrap();
    for d in [dir.parent().unwrap(), dir.as_path()] {
        assert_eq!(mode(d), DIR_MODE, "{}", d.display());
    }
}

#[test]
fn read_gives_a_file_or_none() {
    let (_tmp, _dir, store) = store();
    assert_eq!(store.read(&name("w"), WORKFLOW_FILE).unwrap(), None);
    store
        .save(
            &name("w"),
            files(&[(WORKFLOW_FILE, "doc"), ("step-2.png", "img")]),
        )
        .unwrap();
    assert_eq!(
        store.read(&name("w"), WORKFLOW_FILE).unwrap(),
        Some(b"doc".to_vec())
    );
    assert_eq!(
        store.read(&name("w"), "step-2.png").unwrap(),
        Some(b"img".to_vec())
    );
    assert_eq!(store.read(&name("w"), "step-1.png").unwrap(), None);
    assert_eq!(store.read(&name("v"), WORKFLOW_FILE).unwrap(), None);
}

#[test]
fn names_are_the_real_folders_with_valid_names_sorted() {
    let (_tmp, dir, store) = store();
    assert_eq!(
        store.names().unwrap(),
        Vec::<WorkflowName>::new(),
        "no folder yet: none"
    );
    for n in ["b", "a", "C"] {
        store.save(&name(n), files(&[(WORKFLOW_FILE, n)])).unwrap();
    }
    fs::write(dir.join("file"), "not a workflow").unwrap();
    symlink(dir.join("a"), dir.join("link")).unwrap();
    fs::create_dir(dir.join(".hidden")).unwrap();
    fs::create_dir(dir.join("-bad")).unwrap();
    assert_eq!(store.names().unwrap(), [name("C"), name("a"), name("b")]);
    assert_eq!(
        store.read(&name("link"), WORKFLOW_FILE).unwrap(),
        None,
        "a link is not a workflow"
    );
}

#[test]
fn a_save_refuses_file_names_that_arent_plain() {
    let (_tmp, dir, store) = store();
    for bad in ["", ".", "..", ".hidden", "../escape", "a/b", "/abs"] {
        let refused = store.save(&name("w"), files(&[(WORKFLOW_FILE, "{}"), (bad, "x")]));
        assert!(refused.is_err(), "file name {bad:?}");
    }
    assert!(!dir.join("w").exists(), "a refused save writes nothing");
    assert!(!dir.parent().unwrap().join("escape").exists());
    assert!(entries(&dir).iter().all(|e| !e.starts_with('.')));
}

#[test]
fn a_save_replaces_the_whole_workflow_and_says_so() {
    let (_tmp, dir, store) = store();
    assert!(
        !store
            .save(
                &name("w"),
                files(&[
                    (WORKFLOW_FILE, "old"),
                    ("step-1.png", "1"),
                    ("step-3.png", "3")
                ])
            )
            .unwrap()
    );
    store
        .save(&name("other"), files(&[(WORKFLOW_FILE, "other")]))
        .unwrap();
    assert!(
        store
            .save(
                &name("w"),
                files(&[(WORKFLOW_FILE, "new"), ("step-2.png", "2")])
            )
            .unwrap(),
        "it existed"
    );
    assert_eq!(entries(&dir.join("w")), ["step-2.png", WORKFLOW_FILE]);
    assert_eq!(
        store.read(&name("w"), WORKFLOW_FILE).unwrap(),
        Some(b"new".to_vec())
    );
    assert_eq!(
        store.read(&name("other"), WORKFLOW_FILE).unwrap(),
        Some(b"other".to_vec())
    );
    assert_eq!(entries(&dir), ["other", "w"], "nothing hidden is left");
    assert_eq!(mode(&dir.join("w")), DIR_MODE);
}

#[test]
fn a_save_is_seen_whole_or_not_at_all() {
    let (_tmp, dir, store) = store();
    let store = Arc::new(store);
    let big = |c: char| c.to_string().repeat(256 * 1024);
    let (old, new) = (big('o'), big('n'));
    store
        .save(&name("w"), files(&[(WORKFLOW_FILE, old.as_str())]))
        .unwrap();

    let done = Arc::new(AtomicBool::new(false));
    let reader = {
        let (store, done) = (store.clone(), done.clone());
        let (old, new) = (old.clone().into_bytes(), new.clone().into_bytes());
        std::thread::spawn(move || {
            let mut reads = 0;
            while !done.load(Ordering::SeqCst) || reads < 10 {
                let names = store.names().unwrap();
                assert_eq!(names, [name("w")], "the workflow is never missing");
                let seen = store.read(&name("w"), WORKFLOW_FILE).unwrap();
                assert!(
                    seen.as_deref() == Some(old.as_slice())
                        || seen.as_deref() == Some(new.as_slice()),
                    "read {} bytes: neither the old workflow nor the new one",
                    seen.map_or(0, |s| s.len())
                );
                reads += 1;
            }
        })
    };
    for i in 0..40 {
        let body = if i % 2 == 0 { &new } else { &old };
        store
            .save(&name("w"), files(&[(WORKFLOW_FILE, body.as_str())]))
            .unwrap();
    }
    done.store(true, Ordering::SeqCst);
    reader.join().expect("every read saw a whole workflow");
    assert_eq!(entries(&dir), ["w"]);
}

#[test]
fn forget_deletes_one_workflow_and_says_whether_it_was_there() {
    let (_tmp, dir, store) = store();
    store
        .save(
            &name("w"),
            files(&[(WORKFLOW_FILE, "w"), ("step-1.png", "1")]),
        )
        .unwrap();
    store
        .save(&name("keep"), files(&[(WORKFLOW_FILE, "k")]))
        .unwrap();
    symlink(dir.join("keep"), dir.join("link")).unwrap();

    assert!(store.forget(&name("w")).unwrap());
    assert!(!dir.join("w").exists());
    assert!(!store.forget(&name("w")).unwrap());
    assert!(!store.forget(&name("never")).unwrap());
    assert!(!store.forget(&name("link")).unwrap(), "a link isn't one");
    assert!(fs::symlink_metadata(dir.join("link")).is_ok(), "and stays");
    assert_eq!(
        store.read(&name("keep"), WORKFLOW_FILE).unwrap(),
        Some(b"k".to_vec())
    );
    assert_eq!(store.names().unwrap(), [name("keep")]);
}

#[test]
fn store_errors_are_words_for_the_agent() {
    let e = ports::WorkflowStoreError("the disk is full".to_owned());
    assert_eq!(e.to_string(), "the disk is full");
    let _: &dyn std::error::Error = &e;
}
