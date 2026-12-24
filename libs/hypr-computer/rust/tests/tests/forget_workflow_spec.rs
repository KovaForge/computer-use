//! #197: `forget_workflow` deletes a saved workflow and its reference
//! images. Written from the spec alone; spec197/ says what interface it
//! assumes, spec194/ the store it changes.
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec197/mod.rs"]
mod spec197;

use std::os::unix::fs::{PermissionsExt, symlink};

use serde_json::{Value, json};
use spec194::{BAD_NAME, NO_STORE, WORKFLOW_FILE, image_file, no_such_workflow, valid_name};
use spec197::fake::{Admission, Session, entries};
use spec197::forgot;
use tools::{CallError, Content, Outcome, Registry, ToolOutput};

const PNG: &[u8] = b"\x89PNG not really";

/// A workflow on disk with two reference images and a stray file.
fn make_full(session: &Session, name: &str) {
    session.make(
        name,
        &[
            (WORKFLOW_FILE, b"{\"version\": 1}"),
            (&image_file(2), PNG),
            (&image_file(5), PNG),
            ("notes.txt", b"anything else"),
        ],
    );
}

/// The one text of a result.
fn text(out: &ToolOutput) -> String {
    match out.content.as_slice() {
        [Content::Text(text)] => text.clone(),
        other => panic!("one text expected: {other:?}"),
    }
}

/// `forget_workflow` of `name`, which must give a result.
async fn forget(session: &Session, name: &str) -> ToolOutput {
    session
        .call("forget_workflow", json!({ "name": name }))
        .await
        .expect("a result")
}

#[test]
fn the_texts_name_the_workflow() {
    assert!(valid_name("sign-in"));
    assert_eq!(
        forgot("sign-in"),
        "forgot workflow \"sign-in\" and its reference images"
    );
    assert_eq!(
        no_such_workflow("sign-in"),
        "there is no saved workflow \"sign-in\""
    );
}

#[test]
fn the_tool_is_listed_with_one_required_name() {
    let spec = Registry::builtin()
        .list()
        .into_iter()
        .find(|s| s.name == "forget_workflow")
        .expect("forget_workflow is a tool");
    assert_eq!(spec.input_schema["required"], json!(["name"]));
    assert_eq!(spec.input_schema["additionalProperties"], json!(false));
    assert_eq!(spec.input_schema["properties"]["name"]["type"], "string");
    assert_eq!(
        spec.input_schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["name"]
    );
}

#[tokio::test]
async fn forgetting_deletes_the_folder_and_every_file_in_it() {
    let session = Session::new();
    make_full(&session, "sign-in");
    make_full(&session, "other");
    let out = forget(&session, "sign-in").await;
    assert!(!out.is_error, "{out:?}");
    assert_eq!(text(&out), forgot("sign-in"));
    assert!(!session.folder("sign-in").exists());
    // Nothing else changed.
    assert_eq!(entries(&session.dir), ["other"]);
    assert_eq!(entries(&session.folder("other")).len(), 4);
    assert_eq!(
        std::fs::read(session.folder("other").join(image_file(2))).unwrap(),
        PNG
    );
}

#[tokio::test]
async fn a_workflow_that_cant_be_read_is_forgotten_all_the_same() {
    let session = Session::new();
    session.make("broken", &[(WORKFLOW_FILE, b"{ not json")]);
    session.make("future", &[(WORKFLOW_FILE, b"{\"version\": 2}")]);
    session.make("empty", &[]);
    for name in ["broken", "future", "empty"] {
        let out = forget(&session, name).await;
        assert!(!out.is_error, "{name}: {out:?}");
        assert_eq!(text(&out), forgot(name));
    }
    assert!(entries(&session.dir).is_empty());
}

#[tokio::test]
async fn forgetting_is_final_and_the_name_is_free_again() {
    let session = Session::new();
    make_full(&session, "x");
    assert!(!forget(&session, "x").await.is_error);
    let again = forget(&session, "x").await;
    assert!(again.is_error);
    assert_eq!(text(&again), no_such_workflow("x"));
    // A workflow of that name made again can be forgotten again.
    make_full(&session, "x");
    let out = forget(&session, "x").await;
    assert_eq!(text(&out), forgot("x"));
    assert!(entries(&session.dir).is_empty());
}

#[tokio::test]
async fn an_unknown_name_is_a_failed_call_that_changes_nothing() {
    let session = Session::new();
    make_full(&session, "real");
    let out = forget(&session, "x").await;
    assert!(out.is_error);
    assert_eq!(text(&out), "there is no saved workflow \"x\"");
    assert_eq!(entries(&session.dir), ["real"]);
    assert_eq!(entries(&session.folder("real")).len(), 4);
    // Case counts.
    let out = forget(&session, "REAL").await;
    assert!(out.is_error);
    assert_eq!(text(&out), no_such_workflow("REAL"));
    assert_eq!(entries(&session.dir), ["real"]);
}

#[tokio::test]
async fn a_link_is_not_a_workflow_and_is_left_alone() {
    let session = Session::new();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join(WORKFLOW_FILE), b"{}").unwrap();
    symlink(outside.path(), session.folder("linked")).unwrap();
    symlink("/nonexistent", session.folder("dangling")).unwrap();
    let out = forget(&session, "linked").await;
    assert!(out.is_error);
    assert_eq!(text(&out), no_such_workflow("linked"));
    let out = forget(&session, "dangling").await;
    assert!(out.is_error);
    assert_eq!(text(&out), no_such_workflow("dangling"));
    // The links and what one points at are as they were.
    assert!(session.folder("linked").is_symlink());
    assert!(session.folder("dangling").is_symlink());
    assert_eq!(
        std::fs::read(outside.path().join(WORKFLOW_FILE)).unwrap(),
        b"{}"
    );
}

#[tokio::test]
async fn a_plain_file_is_not_a_workflow_and_is_left_alone() {
    let session = Session::new();
    std::fs::write(session.folder("note"), b"hello").unwrap();
    let out = forget(&session, "note").await;
    assert!(out.is_error);
    assert_eq!(text(&out), no_such_workflow("note"));
    assert_eq!(std::fs::read(session.folder("note")).unwrap(), b"hello");
}

#[tokio::test]
async fn a_hidden_entry_is_not_a_workflow_and_is_left_alone() {
    let session = Session::new();
    // A hidden name is no valid name: bad arguments, and nothing is touched.
    session.make(".hidden", &[(WORKFLOW_FILE, b"{}")]);
    session.make(".x.new", &[(WORKFLOW_FILE, b"{}")]);
    for name in [".hidden", ".x.new", ".", ".."] {
        let out = session
            .call("forget_workflow", json!({ "name": name }))
            .await;
        assert_eq!(
            out,
            Err(CallError::InvalidArguments(BAD_NAME.to_owned())),
            "{name}"
        );
    }
    assert_eq!(entries(&session.dir), [".hidden", ".x.new"]);
    assert_eq!(entries(&session.folder(".hidden")), [WORKFLOW_FILE]);
    assert_eq!(entries(&session.folder(".x.new")), [WORKFLOW_FILE]);
    // The parent of the store is not reachable by a name either.
    let outside = session.dir.parent().unwrap().to_owned();
    let before = entries(&outside);
    for name in ["../workflows", "a/b", "workflows/../workflows"] {
        let out = session
            .call("forget_workflow", json!({ "name": name }))
            .await;
        assert_eq!(out, Err(CallError::InvalidArguments(BAD_NAME.to_owned())));
    }
    assert_eq!(entries(&outside), before);
}

#[tokio::test]
async fn a_bad_name_is_invalid_arguments_and_never_repeated() {
    let session = Session::new();
    make_full(&session, "keep");
    let long = "x".repeat(65);
    let bad: Vec<Value> = vec![
        json!(""),
        json!("a b"),
        json!("é"),
        json!("-x"),
        json!(long),
        json!(7),
        json!(null),
        json!(["keep"]),
        json!({"name": "keep"}),
    ];
    for name in bad {
        let out = session
            .call("forget_workflow", json!({ "name": name }))
            .await;
        assert_eq!(
            out,
            Err(CallError::InvalidArguments(BAD_NAME.to_owned())),
            "{name}"
        );
    }
    assert_eq!(entries(&session.dir), ["keep"]);
    assert_eq!(entries(&session.folder("keep")).len(), 4);
}

#[tokio::test]
async fn a_missing_or_extra_argument_is_invalid() {
    let session = Session::new();
    make_full(&session, "keep");
    for args in [
        json!({}),
        json!({"name": "keep", "all": true}),
        json!({"names": "keep"}),
    ] {
        let out = session.call("forget_workflow", args.clone()).await;
        assert!(
            matches!(out, Err(CallError::InvalidArguments(_))),
            "{args}: {out:?}"
        );
    }
    assert_eq!(entries(&session.dir), ["keep"]);
}

#[tokio::test]
async fn with_no_store_it_says_there_is_nowhere_to_keep_workflows() {
    let session = Session::without_store();
    let out = forget(&session, "x").await;
    assert!(out.is_error);
    assert_eq!(text(&out), NO_STORE);
    // A bad name is still bad arguments, before the store is asked.
    let out = session
        .call("forget_workflow", json!({ "name": "a/b" }))
        .await;
    assert_eq!(out, Err(CallError::InvalidArguments(BAD_NAME.to_owned())));
}

#[tokio::test]
async fn a_store_that_fails_says_why() {
    let session = Session::new();
    make_full(&session, "stuck");
    // Without the right to delete from the store's folder nothing can go.
    std::fs::set_permissions(&session.dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let probe = session.dir.join(".probe");
    let can_still_write = std::fs::write(&probe, b"").is_ok();
    let out = forget(&session, "stuck").await;
    std::fs::set_permissions(&session.dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    if can_still_write {
        return; // Running as a user no mode stops (root): nothing to show.
    }
    assert!(out.is_error);
    let said = text(&out);
    assert!(
        said.starts_with("can't forget workflow \"stuck\": ") && said.len() > 34,
        "{said}"
    );
    // The workflow is still all there.
    assert_eq!(entries(&session.folder("stuck")).len(), 4);
}

#[tokio::test]
async fn the_call_is_logged_with_the_name_as_given() {
    let session = Session::new();
    make_full(&session, "sign-in");
    forget(&session, "sign-in").await;
    forget(&session, "sign-in").await;
    let _ = session
        .call("forget_workflow", json!({ "name": "a/b" }))
        .await;
    let log = session.logged();
    let tools: Vec<_> = log.iter().map(|l| (l.tool.as_str(), l.result)).collect();
    assert_eq!(
        tools,
        [
            ("forget_workflow", Outcome::Ok),
            ("forget_workflow", Outcome::Error),
            ("forget_workflow", Outcome::Invalid),
        ]
    );
    let name = |i: usize| {
        log[i]
            .arguments
            .as_ref()
            .and_then(|a| a.get("name"))
            .cloned()
    };
    assert_eq!(name(0), Some(json!("sign-in")));
    assert_eq!(name(1), Some(json!("sign-in")));
    assert_eq!(name(2), Some(json!("a/b")));
}

#[tokio::test]
async fn a_call_with_no_store_is_logged_as_failed() {
    let session = Session::without_store();
    forget(&session, "x").await;
    let log = session.logged();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].result, Outcome::Error);
    assert_eq!(
        log[0].arguments.as_ref().and_then(|a| a.get("name")),
        Some(&json!("x"))
    );
}

#[tokio::test]
async fn the_session_can_refuse_the_call_and_the_workflow_stays() {
    let session = Session::new();
    make_full(&session, "keep");
    session.set_admission(Admission::Refuse);
    let out = forget(&session, "keep").await;
    assert!(out.is_error);
    assert_eq!(entries(&session.folder("keep")).len(), 4);
    assert_eq!(session.logged()[0].result, Outcome::Error);

    session.set_admission(Admission::Stop);
    let out = forget(&session, "keep").await;
    assert!(out.is_error);
    assert_eq!(entries(&session.folder("keep")).len(), 4);
    assert_eq!(session.logged()[1].result, Outcome::Stopped);

    session.set_admission(Admission::Let);
    assert_eq!(text(&forget(&session, "keep").await), forgot("keep"));
}

/// The text `run_workflow`'s listing carries: its description, for this
/// session.
fn run_workflow_description(session: &Session) -> String {
    Registry::builtin()
        .list_for(session)
        .into_iter()
        .find(|s| s.name == "run_workflow")
        .expect("run_workflow is a tool")
        .description
        .into_owned()
}

#[tokio::test]
async fn a_forgotten_workflow_leaves_run_workflows_listing() {
    let session = Session::new();
    let wf = |name: &str| -> Vec<(&'static str, Vec<u8>)> {
        let doc = json!({"version": 1, "name": name, "description": "Does a thing.",
                         "inputs": [], "steps": []});
        vec![(WORKFLOW_FILE, doc.to_string().into_bytes())]
    };
    for name in ["zz-doomed", "zz-kept"] {
        let files = wf(name);
        let files: Vec<(&str, &[u8])> = files.iter().map(|(f, b)| (*f, b.as_slice())).collect();
        session.make(name, &files);
    }
    let before = run_workflow_description(&session);
    assert!(
        before.contains("zz-doomed") && before.contains("zz-kept"),
        "{before}"
    );
    assert_eq!(
        text(&forget(&session, "zz-doomed").await),
        forgot("zz-doomed")
    );
    let after = run_workflow_description(&session);
    assert!(!after.contains("zz-doomed"), "{after}");
    assert!(after.contains("zz-kept"), "{after}");
}

#[tokio::test]
async fn run_workflow_says_there_is_no_such_workflow_for_a_forgotten_one() {
    let session = Session::new();
    let doc = json!({"version": 1, "name": "gone", "description": "Does a thing.",
                     "inputs": [], "steps": []});
    session.make("gone", &[(WORKFLOW_FILE, doc.to_string().as_bytes())]);
    forget(&session, "gone").await;
    let out = session
        .call("run_workflow", json!({ "name": "gone" }))
        .await
        .expect("a result");
    assert!(out.is_error);
    assert_eq!(text(&out), no_such_workflow("gone"));
}
