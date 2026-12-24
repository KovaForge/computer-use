//! #194: `save_workflow` writes the session's recorded steps as a named
//! workflow (0600 files in 0700 folders under the user's data dir), with
//! typed texts and URLs as required inputs that hold nothing unless fixed,
//! secrets written nowhere, from a chosen step, replacing one of the same
//! name. Driven through `tools::Registry` with a fake session (spec194/fake.rs)
//! and a real store on a temporary folder. Written from the spec alone;
//! spec194/ says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../spec194/fake.rs"]
mod fake;
#[path = "../spec194/mod.rs"]
mod spec194;

use std::borrow::Cow;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use fake::{Session, files_holding};
use serde_json::{Value, json};
use spec194::{
    BAD_DESCRIPTION, BAD_NAME, BOTH_FIXED_AND_SECRET, DIR_MODE, FILE_MODE, NO_STORE, Saved,
    WORKFLOW_FILE, describe_inputs, expected_document, image_file, inputs_of, nothing_to_save,
    saved_text, unmatched, valid_description, valid_name, workflows_dir,
};
use tools::{Outcome, RecordedStep, Registry};

// ---- The helpers' own rules ----

#[test]
fn the_store_is_in_the_data_dir() {
    let at = |p: &str| Some(PathBuf::from(p));
    assert_eq!(
        workflows_dir(Some("/d"), Some("/h")),
        at("/d/hypr-computer/workflows")
    );
    assert_eq!(
        workflows_dir(None, Some("/h")),
        at("/h/.local/share/hypr-computer/workflows")
    );
    assert_eq!(
        workflows_dir(Some(""), Some("/h")),
        at("/h/.local/share/hypr-computer/workflows")
    );
    assert_eq!(
        workflows_dir(Some("rel"), Some("/h")),
        at("/h/.local/share/hypr-computer/workflows")
    );
    assert_eq!(workflows_dir(None, Some("rel")), None);
    assert_eq!(workflows_dir(None, None), None);
}

/// Names the rule refuses.
const BAD_NAMES: [&str; 10] = [
    "", ".", "..", ".hidden", "-x", "_x", "a/b", "a b", "é", "x\n",
];

#[test]
fn names_are_plain_file_names() {
    for good in ["a", "sign-in", "Report_2.v1", "x".repeat(64).as_str()] {
        assert!(valid_name(good), "{good}");
    }
    for bad in BAD_NAMES {
        assert!(!valid_name(bad), "{bad}");
    }
    assert!(!valid_name(&"x".repeat(65)));
    assert!(valid_description("Signs in."));
    for bad in [
        "",
        "   ",
        "two\nlines",
        "tab\there",
        "x".repeat(201).as_str(),
    ] {
        assert!(!valid_description(bad), "{bad:?}");
    }
}

#[test]
fn the_documented_example_is_what_saving_writes() {
    let steps = [
        Saved {
            tool: "open_url",
            arguments: json!({"url": "https://example.com/login", "screenshot": false}),
            reference: None,
        },
        Saved {
            tool: "click",
            arguments: json!({"x": 640, "y": 400, "screenshot": true}),
            reference: Some((608, 368)),
        },
        Saved {
            tool: "type",
            arguments: json!({"text": "ada"}),
            reference: None,
        },
        Saved {
            tool: "key",
            arguments: json!({"keys": "Tab"}),
            reference: None,
        },
        Saved {
            tool: "type",
            arguments: json!({"text": "hunter2"}),
            reference: None,
        },
        Saved {
            tool: "key",
            arguments: json!({"keys": "Return"}),
            reference: None,
        },
    ];
    let document = expected_document(
        "sign-in",
        "Signs in to the example site.",
        &steps,
        &[],
        &["hunter2"],
    );
    assert_eq!(
        document,
        json!({
            "version": 1,
            "name": "sign-in",
            "description": "Signs in to the example site.",
            "inputs": [
                {"name": "url_1", "kind": "url"},
                {"name": "text_1", "kind": "text"},
                {"name": "secret_1", "kind": "secret"},
            ],
            "steps": [
                {"tool": "open_url", "arguments": {"url": {"input": "url_1"}}},
                {"tool": "click", "arguments": {"x": 640, "y": 400},
                 "reference": {"left": 608, "top": 368, "image": "step-2.png"}},
                {"tool": "type", "arguments": {"text": {"input": "text_1"}}},
                {"tool": "key", "arguments": {"keys": "Tab"}},
                {"tool": "type", "arguments": {"text": {"input": "secret_1"}}},
                {"tool": "key", "arguments": {"keys": "Return"}},
            ],
        })
    );
    for typed in ["hunter2", "ada", "example.com"] {
        assert!(!document.to_string().contains(typed), "{typed}");
    }
    assert_eq!(
        saved_text(false, "sign-in", (3, 8), 6, &inputs_of(&document)),
        "saved workflow \"sign-in\": 6 steps (session steps 3 to 8)\n\
         inputs: url_1 (url), text_1 (text), secret_1 (secret)"
    );
}

#[test]
fn fixed_stays_literal_and_equal_strings_share_an_input() {
    let typed = |text: &str| Saved {
        tool: "type",
        arguments: json!({ "text": text }),
        reference: None,
    };
    let steps = [typed("a"), typed("b"), typed("a"), typed("Keep")];
    let document = expected_document("w", "d", &steps, &["Keep"], &[]);
    let texts: Vec<_> = document["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["arguments"]["text"].clone())
        .collect();
    assert_eq!(
        texts,
        [
            json!({"input": "text_1"}),
            json!({"input": "text_2"}),
            json!({"input": "text_1"}),
            json!("Keep"),
        ]
    );
    assert_eq!(
        describe_inputs(&inputs_of(&document)),
        "text_1 (text), text_2 (text)"
    );
    assert_eq!(describe_inputs(&[]), "none");
    assert_eq!(
        saved_text(true, "w", (1, 1), 1, &[]),
        "replaced workflow \"w\": 1 step (session steps 1 to 1)\ninputs: none"
    );
}

// ---- Saving, through the guard ----

/// The recorded steps as [`expected_document`] takes them.
fn saved(steps: &[RecordedStep]) -> Vec<Saved<'_>> {
    steps
        .iter()
        .map(|st| Saved {
            tool: &st.tool,
            arguments: Value::Object(st.arguments.clone()),
            reference: st.reference.as_ref().map(|r| (r.left, r.top)),
        })
        .collect()
}

/// Decodes a reference image: it must be 64×64 8-bit RGBA; its bytes.
fn rgba(path: &Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (64, 64), "{}", path.display());
    assert_eq!(info.color_type, png::ColorType::Rgba, "{}", path.display());
    assert_eq!(info.bit_depth, png::BitDepth::Eight, "{}", path.display());
    buf.truncate(info.buffer_size());
    buf
}

/// Does one step of every kind a workflow holds: 7 steps, three with a
/// reference (click 2, scroll 5, drag 6).
async fn every_kind_of_step(s: &Session) {
    s.ok("open_url", json!({"url": "https://example.com/login"}))
        .await;
    s.ok("click", json!({"x": 640, "y": 400, "screenshot": true}))
        .await;
    s.ok("type", json!({"text": "ada lovelace"})).await;
    s.ok("key", json!({"keys": "Tab"})).await;
    s.ok("scroll", json!({"x": 10, "y": 790, "amount": 2}))
        .await;
    s.ok("drag", json!({"x1": 1270, "y1": 5, "x2": 600, "y2": 300}))
        .await;
    s.ok("move", json!({"x": 1, "y": 2})).await;
}

#[tokio::test]
async fn saving_writes_the_recorded_steps_in_format_1() {
    let s = Session::new();
    every_kind_of_step(&s).await;
    let steps = s.recording.steps();
    assert_eq!(steps.len(), 7, "the fake session records each step");

    let text = s
        .save(json!({"name": "sign-in", "description": "Signs in to the example site."}))
        .await;

    let expected = expected_document(
        "sign-in",
        "Signs in to the example site.",
        &saved(&steps),
        &[],
        &[],
    );
    assert_eq!(s.document("sign-in"), expected);
    assert_eq!(s.document("sign-in")["version"], json!(1));
    assert_eq!(
        text,
        saved_text(false, "sign-in", (1, 7), 7, &inputs_of(&expected))
    );
    assert_eq!(
        text,
        "saved workflow \"sign-in\": 7 steps (session steps 1 to 7)\n\
         inputs: url_1 (url), text_1 (text)"
    );
}

#[tokio::test]
async fn each_targeted_step_has_its_reference_image_and_no_other_does() {
    let s = Session::new();
    every_kind_of_step(&s).await;
    let steps = s.recording.steps();
    s.save(json!({"name": "w", "description": "Every kind of step."}))
        .await;

    let mut want = vec![WORKFLOW_FILE.to_owned()];
    for (i, step) in (1..).zip(&steps) {
        let image = s.folder("w").join(image_file(i));
        match &step.reference {
            Some(reference) => {
                assert_eq!(
                    rgba(&image),
                    reference.rgba,
                    "step {i}'s image is its recorded pixels"
                );
                assert_eq!(
                    s.document("w")["steps"][i - 1]["reference"],
                    json!({"left": reference.left, "top": reference.top, "image": image_file(i)})
                );
                want.push(image_file(i));
            }
            None => {
                assert!(!image.exists(), "step {i} ({}) has no image", step.tool);
                assert!(s.document("w")["steps"][i - 1].get("reference").is_none());
            }
        }
    }
    want.sort();
    assert_eq!(s.files("w"), want);
    assert_eq!(
        want.len(),
        4,
        "the click, the scroll and the drag have images"
    );
}

#[tokio::test]
async fn typed_text_and_urls_are_required_inputs_that_hold_nothing() {
    let s = Session::new();
    let (url, typed) = ("https://example.com/hcUrlQ7x", "hcTypedW3k9");
    s.ok("open_url", json!({ "url": url })).await;
    s.ok("type", json!({ "text": typed })).await;
    s.ok("key", json!({"keys": "Return"})).await;
    let text = s
        .save(json!({"name": "w", "description": "Types a thing."}))
        .await;

    let document = s.document("w");
    assert_eq!(
        document["inputs"],
        json!([{"name": "url_1", "kind": "url"}, {"name": "text_1", "kind": "text"}]),
        "no input holds a value or a default"
    );
    assert_eq!(
        document["steps"][0]["arguments"],
        json!({"url": {"input": "url_1"}})
    );
    assert_eq!(
        document["steps"][1]["arguments"],
        json!({"text": {"input": "text_1"}})
    );
    for needle in [url, typed, "hcUrlQ7x"] {
        assert_eq!(
            files_holding(s.root.path(), needle),
            Vec::<PathBuf>::new(),
            "{needle:?} was typed, not fixed: no file may hold it"
        );
        assert!(
            !text.contains(needle),
            "the answer holds {needle:?}: {text}"
        );
    }
    assert!(
        text.ends_with("inputs: url_1 (url), text_1 (text)"),
        "{text}"
    );
}

#[tokio::test]
async fn fixed_strings_are_written_as_they_are() {
    let s = Session::new();
    s.ok("open_url", json!({"url": "https://example.com/fixedPage"}))
        .await;
    s.ok("type", json!({"text": "hcFixedP2"})).await;
    s.ok("type", json!({"text": "hcLooseM5"})).await;
    let text = s
        .save(json!({
            "name": "w",
            "description": "Half fixed.",
            "fixed": ["https://example.com/fixedPage", "hcFixedP2"],
        }))
        .await;

    let document = s.document("w");
    assert_eq!(
        document["steps"][0]["arguments"],
        json!({"url": "https://example.com/fixedPage"})
    );
    assert_eq!(
        document["steps"][1]["arguments"],
        json!({"text": "hcFixedP2"})
    );
    assert_eq!(
        document["steps"][2]["arguments"],
        json!({"text": {"input": "text_1"}})
    );
    assert_eq!(
        document["inputs"],
        json!([{"name": "text_1", "kind": "text"}])
    );
    assert!(files_holding(s.root.path(), "hcLooseM5").is_empty());
    assert!(text.ends_with("inputs: text_1 (text)"), "{text}");
}

#[tokio::test]
async fn equal_strings_share_one_input_per_kind() {
    let s = Session::new();
    s.ok("type", json!({"text": "same"})).await;
    s.ok("type", json!({"text": "other"})).await;
    s.ok("type", json!({"text": "same"})).await;
    s.ok("open_url", json!({"url": "https://same.example"}))
        .await;
    s.save(json!({"name": "w", "description": "Shares."})).await;
    let document = s.document("w");
    let slots: Vec<Value> = document["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|st| st["arguments"].clone())
        .collect();
    assert_eq!(
        slots,
        [
            json!({"text": {"input": "text_1"}}),
            json!({"text": {"input": "text_2"}}),
            json!({"text": {"input": "text_1"}}),
            json!({"url": {"input": "url_1"}}),
        ]
    );
}

#[tokio::test]
async fn secrets_are_written_nowhere_and_logged_by_their_length() {
    let s = Session::new();
    let secret = "hcSecretZ8q!";
    s.ok("type", json!({"text": "ada"})).await;
    s.ok("key", json!({"keys": "Tab"})).await;
    s.ok("type", json!({ "text": secret })).await;
    s.ok("type", json!({ "text": secret })).await;
    let text = s
        .save(json!({
            "name": "w",
            "description": "Signs in.",
            "fixed": ["ada"],
            "secret": [secret],
        }))
        .await;

    let document = s.document("w");
    assert_eq!(
        document["inputs"],
        json!([{"name": "secret_1", "kind": "secret"}])
    );
    for i in [2, 3] {
        assert_eq!(
            document["steps"][i]["arguments"],
            json!({"text": {"input": "secret_1"}})
        );
    }
    assert_eq!(
        files_holding(s.root.path(), secret),
        Vec::<PathBuf>::new(),
        "a secret reaches no file"
    );
    assert!(!text.contains(secret), "{text}");
    assert!(text.ends_with("inputs: secret_1 (secret)"), "{text}");

    let logged = s.last_logged("save_workflow");
    assert_eq!(logged.result, Outcome::Ok);
    let arguments = Value::Object(logged.arguments.expect("its arguments"));
    assert_eq!(
        arguments["secret"],
        json!([{"characters": secret.chars().count()}]),
        "the log keeps only each secret's length"
    );
    assert_eq!(
        arguments["fixed"],
        json!([{"characters": 3}]),
        "the log keeps only each fixed text's length too"
    );
    assert_eq!(arguments["name"], json!("w"));
    assert!(!arguments.to_string().contains(secret));
}

/// The action log holds no typed text or URL in plain text, fixed ones
/// included: like `type`, only their lengths, whether the save succeeds or
/// is refused.
#[tokio::test]
async fn fixed_texts_and_urls_are_logged_by_their_length_only() {
    let s = Session::new();
    let url = "https://example.com/hcFixedUrlQ7";
    let typed = "hcFixedTextW3";
    let secret = "hcSecretK9v";
    s.ok("open_url", json!({ "url": url })).await;
    s.ok("type", json!({ "text": typed })).await;
    s.ok("type", json!({ "text": secret })).await;
    let in_plain = |arguments: &Value| {
        let flat = arguments.to_string();
        [url, typed, secret, "hcUnmatchedR4"]
            .into_iter()
            .filter(|t| flat.contains(t))
            .collect::<Vec<_>>()
    };

    s.save(json!({
        "name": "w",
        "description": "Fixed.",
        "fixed": [url, typed],
        "secret": [secret],
    }))
    .await;
    let logged = s.last_logged("save_workflow");
    assert_eq!(logged.result, Outcome::Ok);
    let arguments = Value::Object(logged.arguments.expect("its arguments"));
    assert_eq!(
        arguments["fixed"],
        json!([
            {"characters": url.chars().count()},
            {"characters": typed.chars().count()},
        ]),
        "{arguments}"
    );
    assert_eq!(
        arguments["secret"],
        json!([{"characters": secret.chars().count()}])
    );
    assert_eq!(arguments["name"], json!("w"));
    assert_eq!(arguments["description"], json!("Fixed."));
    assert_eq!(in_plain(&arguments), Vec::<&str>::new(), "{arguments}");

    // As `type` logs its text: the same shape for the same string.
    let typed_log = s
        .logged()
        .into_iter()
        .find(|l| l.tool == "type")
        .expect("type is logged");
    let typed_arguments = Value::Object(typed_log.arguments.expect("its arguments"));
    assert_eq!(arguments["fixed"][1], typed_arguments["text"]);

    // A refused save keeps them out of the log too.
    for refused in [
        json!({"name": "w", "description": "d", "fixed": [url, "hcUnmatchedR4"]}),
        json!({"name": "w", "description": "d", "fixed": [typed], "secret": [typed]}),
        json!({"name": "w", "description": "d", "fixed": "hcUnmatchedR4"}),
    ] {
        s.invalid(refused).await;
        let logged = s.last_logged("save_workflow");
        assert_eq!(logged.result, Outcome::Invalid);
        let arguments = Value::Object(logged.arguments.expect("its arguments"));
        assert_eq!(in_plain(&arguments), Vec::<&str>::new(), "{arguments}");
    }
}

#[tokio::test]
async fn from_step_saves_that_step_and_the_ones_after_it() {
    let s = Session::new();
    for x in 1..=5 {
        s.ok("move", json!({"x": x, "y": 1})).await;
    }
    let steps = s.recording.steps();
    let text = s
        .save(json!({"name": "w", "description": "The last three.", "from_step": 3}))
        .await;
    assert_eq!(
        text,
        "saved workflow \"w\": 3 steps (session steps 3 to 5)\ninputs: none"
    );
    assert_eq!(
        s.document("w"),
        expected_document("w", "The last three.", &saved(&steps[2..]), &[], &[])
    );

    let text = s
        .save(json!({"name": "w", "description": "Just the last.", "from_step": 5}))
        .await;
    assert_eq!(
        text,
        "replaced workflow \"w\": 1 step (session steps 5 to 5)\ninputs: none"
    );
}

#[tokio::test]
async fn from_step_past_the_last_step_has_nothing_to_save() {
    let s = Session::new();
    s.ok("move", json!({"x": 1, "y": 1})).await;
    s.ok("move", json!({"x": 2, "y": 1})).await;
    assert_eq!(
        s.failed(json!({"name": "w", "description": "d", "from_step": 3}))
            .await,
        nothing_to_save(3, Some((1, 2)))
    );
    assert_eq!(
        s.failed(json!({"name": "w", "description": "d", "from_step": 3}))
            .await,
        "there are no recorded steps from step 3: this session holds steps 1 to 2"
    );
    assert!(s.entries().iter().all(|e| e != "w"), "{:?}", s.entries());
    assert_eq!(s.last_logged("save_workflow").result, Outcome::Error);
}

#[tokio::test]
async fn a_session_with_no_steps_has_nothing_to_save() {
    let s = Session::new();
    s.ok("screenshot", json!({})).await;
    assert_eq!(
        s.failed(json!({"name": "w", "description": "d"})).await,
        "this session has no recorded steps to save"
    );
    assert!(!s.folder("w").exists());
}

#[tokio::test]
async fn bad_names_are_refused_and_nothing_is_written() {
    let s = Session::new();
    s.ok("move", json!({"x": 1, "y": 1})).await;
    let long = "x".repeat(65);
    for bad in BAD_NAMES.iter().copied().chain([long.as_str()]) {
        assert_eq!(
            s.invalid(json!({"name": bad, "description": "d"})).await,
            BAD_NAME,
            "name {bad:?}"
        );
    }
    for bad in [json!(7), json!(null), json!(["w"])] {
        assert_eq!(
            s.invalid(json!({"name": bad, "description": "d"})).await,
            BAD_NAME
        );
    }
    assert_eq!(s.invalid(json!({"description": "d"})).await, BAD_NAME);
    let err = s
        .call("save_workflow", json!({"name": "../w", "description": "d"}))
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), format!("invalid arguments: {BAD_NAME}"));
    assert_eq!(s.last_logged("save_workflow").result, Outcome::Invalid);
    assert!(s.entries().is_empty(), "{:?}", s.entries());
    assert!(!s.root.path().join("w").exists());
}

#[tokio::test]
async fn bad_arguments_are_refused_with_their_texts_in_order() {
    let s = Session::new();
    s.ok("type", json!({"text": "one"})).await;
    s.ok("type", json!({"text": "two"})).await;
    let with = |extra: Value| {
        let mut args = json!({"name": "w", "description": "d"});
        for (k, v) in extra.as_object().unwrap() {
            args[k] = v.clone();
        }
        args
    };

    for bad in [
        json!(""),
        json!("   "),
        json!("two\nlines"),
        json!("x".repeat(201)),
        json!(3),
    ] {
        assert_eq!(
            s.invalid(with(json!({ "description": bad }))).await,
            BAD_DESCRIPTION,
            "description {bad}"
        );
    }
    assert_eq!(
        s.invalid(json!({"name": "w"})).await,
        BAD_DESCRIPTION,
        "description is required"
    );
    assert_eq!(
        s.invalid(json!({"name": "-w", "description": ""})).await,
        BAD_NAME,
        "the name is checked first"
    );
    for bad in [json!(0), json!(-1), json!(1.5), json!("2")] {
        assert_eq!(
            s.invalid(with(json!({ "from_step": bad }))).await,
            "`from_step` must be a whole number from 1",
            "from_step {bad}"
        );
    }
    for list in ["fixed", "secret"] {
        for bad in [json!("one"), json!([1]), json!(["one", null]), json!({})] {
            assert_eq!(
                s.invalid(with(json!({ list: bad }))).await,
                format!("`{list}` must be a list of strings"),
                "{list} {bad}"
            );
        }
        assert_eq!(
            s.invalid(with(json!({ list: ["one", "hcNoSuchText"] })))
                .await,
            unmatched(list, 2)
        );
    }
    assert_eq!(
        unmatched("fixed", 2),
        "item 2 of `fixed` matches no typed text or URL in the steps saved"
    );
    assert_eq!(
        s.invalid(with(json!({"fixed": ["one"], "secret": ["two", "one"]})))
            .await,
        BOTH_FIXED_AND_SECRET
    );
    assert_eq!(
        s.invalid(with(
            json!({"fixed": ["one", "hcNoSuchText"], "secret": ["one"]})
        ))
        .await,
        BOTH_FIXED_AND_SECRET,
        "both is checked before matching"
    );
    assert_eq!(
        s.invalid(with(json!({"from_step": 2, "fixed": ["one"]})))
            .await,
        unmatched("fixed", 1),
        "only the steps saved count"
    );
    assert!(s.entries().is_empty(), "{:?}", s.entries());
    assert!(
        s.logged()
            .iter()
            .filter(|l| l.tool == "save_workflow")
            .all(|l| l.result == Outcome::Invalid)
    );
}

#[tokio::test]
async fn without_a_store_saving_says_there_is_nowhere_to_keep_it() {
    let s = Session::without_store();
    s.ok("move", json!({"x": 1, "y": 1})).await;
    assert_eq!(
        s.failed(json!({"name": "w", "description": "d"})).await,
        NO_STORE
    );
    assert_eq!(
        NO_STORE,
        "there is nowhere to keep workflows: neither HOME nor XDG_DATA_HOME is set"
    );
    assert_eq!(s.last_logged("save_workflow").result, Outcome::Error);
    assert!(fake::entries(s.root.path()).is_empty());
}

#[tokio::test]
async fn folders_are_0700_and_files_0600() {
    let s = Session::new();
    // The data dir's own hypr-computer dir exists already, too open.
    let own = s.dir().parent().unwrap().to_path_buf();
    fs::create_dir_all(&own).unwrap();
    fs::set_permissions(&own, fs::Permissions::from_mode(0o755)).unwrap();
    every_kind_of_step(&s).await;
    s.save(json!({"name": "w", "description": "d"})).await;

    let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777;
    for dir in [own.clone(), s.dir(), s.folder("w")] {
        assert_eq!(mode(&dir), DIR_MODE, "{}", dir.display());
    }
    for file in s.files("w") {
        let file = s.folder("w").join(file);
        assert!(file.is_file());
        assert_eq!(mode(&file), FILE_MODE, "{}", file.display());
    }
    // A second save, a replace, keeps them so.
    s.save(json!({"name": "w", "description": "again"})).await;
    for dir in [own, s.dir(), s.folder("w")] {
        assert_eq!(mode(&dir), DIR_MODE, "{}", dir.display());
    }
    for file in s.files("w") {
        assert_eq!(mode(&s.folder("w").join(file)), FILE_MODE);
    }
}

#[tokio::test]
async fn saving_under_a_name_replaces_the_whole_workflow() {
    let s = Session::new();
    s.ok("click", json!({"x": 100, "y": 100})).await;
    s.ok("click", json!({"x": 200, "y": 200})).await;
    s.ok("type", json!({"text": "hello"})).await;
    let first = s.save(json!({"name": "w", "description": "First."})).await;
    assert!(
        first.starts_with("saved workflow \"w\": 3 steps"),
        "{first}"
    );
    assert_eq!(s.files("w"), ["step-1.png", "step-2.png", "workflow.json"]);

    s.ok("key", json!({"keys": "Return"})).await;
    let second = s
        .save(json!({"name": "w", "description": "Second.", "from_step": 3}))
        .await;
    assert_eq!(
        second,
        "replaced workflow \"w\": 2 steps (session steps 3 to 4)\ninputs: text_1 (text)"
    );
    assert_eq!(
        s.files("w"),
        ["workflow.json"],
        "the old images are gone with the old workflow"
    );
    assert_eq!(s.document("w")["description"], json!("Second."));
    assert_eq!(
        s.entries(),
        ["w"],
        "no hidden entry is left behind, and no other"
    );
}

#[tokio::test]
async fn a_refused_save_leaves_the_saved_workflow_as_it_was() {
    let s = Session::new();
    s.ok("click", json!({"x": 100, "y": 100})).await;
    s.save(json!({"name": "w", "description": "Kept."})).await;
    let before = s.document("w");
    let files = s.files("w");

    s.invalid(json!({"name": "w", "description": "Lost.", "fixed": ["nope"]}))
        .await;
    s.failed(json!({"name": "w", "description": "Lost.", "from_step": 9}))
        .await;
    assert_eq!(s.document("w"), before);
    assert_eq!(s.files("w"), files);
    assert_eq!(s.entries(), ["w"]);
}

#[tokio::test]
async fn other_workflows_are_untouched_by_a_save() {
    let s = Session::new();
    s.ok("click", json!({"x": 100, "y": 100})).await;
    s.save(json!({"name": "a", "description": "A."})).await;
    let a = s.document("a");
    s.ok("move", json!({"x": 1, "y": 1})).await;
    s.save(json!({"name": "b", "description": "B.", "from_step": 2}))
        .await;
    s.save(json!({"name": "B", "description": "Big B.", "from_step": 2}))
        .await;
    assert_eq!(s.document("a"), a);
    assert_eq!(s.files("a"), ["step-1.png", "workflow.json"]);
    assert_eq!(s.entries(), ["B", "a", "b"], "names are case-sensitive");
}

#[tokio::test]
async fn saving_is_not_a_step_and_changes_no_recording() {
    let s = Session::new();
    s.ok("move", json!({"x": 1, "y": 1})).await;
    let before = s.recording.steps();
    s.save(json!({"name": "w", "description": "d"})).await;
    s.invalid(json!({"name": "-", "description": "d"})).await;
    assert_eq!(s.recording.steps(), before);
}

#[tokio::test]
async fn the_limits_dont_check_a_save_and_read_only_lets_it_through() {
    let s = Session::new();
    s.ok("move", json!({"x": 1, "y": 1})).await;
    s.set_read_only(true);
    let refused = s.call("move", json!({"x": 2, "y": 2})).await.unwrap();
    assert!(refused.is_error, "read-only refuses input: {refused:?}");
    let asked = s.asked().len();

    s.save(json!({"name": "w", "description": "d"})).await;
    assert_eq!(
        s.asked().len(),
        asked,
        "save_workflow asks the limits nothing: {:?}",
        s.asked()
    );
    assert!(s.folder("w").join(WORKFLOW_FILE).is_file());
}

#[tokio::test]
async fn a_stopped_agent_saves_nothing() {
    let s = Session::new();
    s.ok("move", json!({"x": 1, "y": 1})).await;
    s.set_stopped(true);
    let out = s
        .call("save_workflow", json!({"name": "w", "description": "d"}))
        .await
        .unwrap();
    assert!(out.is_error, "{out:?}");
    assert_eq!(s.last_logged("save_workflow").result, Outcome::Stopped);
    assert!(s.entries().is_empty(), "{:?}", s.entries());
}

// ---- The registry ----

#[tokio::test]
async fn save_workflow_is_a_listed_tool_that_isnt_read_only() {
    let registry = Registry::builtin();
    let spec = registry
        .list()
        .into_iter()
        .find(|t| t.name == "save_workflow")
        .expect("save_workflow is in tools/list");
    let description: Cow<'static, str> = spec.description.clone();
    for word in ["save", "workflow", "fixed", "secret"] {
        assert!(
            description.to_lowercase().contains(word),
            "the description mentions {word}: {description}"
        );
    }
    let schema = Value::Object(spec.input_schema.clone());
    assert_eq!(schema["type"], json!("object"));
    assert_eq!(schema["additionalProperties"], json!(false));
    let mut required: Vec<&str> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    required.sort_unstable();
    assert_eq!(required, ["description", "name"]);
    let mut properties: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    properties.sort();
    assert_eq!(
        properties,
        [
            "description",
            "fixed",
            "from_step",
            "inputs",
            "name",
            "secret"
        ],
        "#206 adds `inputs`"
    );
    assert_eq!(schema["properties"]["fixed"]["type"], json!("array"));
    assert_eq!(schema["properties"]["secret"]["type"], json!("array"));
    assert_eq!(schema["properties"]["from_step"]["type"], json!("integer"));
    assert!(
        !registry.only_reads("save_workflow"),
        "it writes files: readOnlyHint is false"
    );
}

#[tokio::test]
async fn a_sessions_list_is_the_plain_list_while_no_workflow_is_saved() {
    let registry = Registry::builtin();
    let s = Session::new();
    assert_eq!(registry.list_for(&s), registry.list());
    let s = Session::without_store();
    assert_eq!(registry.list_for(&s), registry.list());
}

/// A session that says nothing of workflows: `Admit`'s defaults.
struct Plain;

impl tools::Admit for Plain {
    fn admit(&self) -> ports::BoxFuture<'_, Result<std::sync::Arc<dyn ports::Screen>, String>> {
        Box::pin(async { Err("no screen".to_owned()) })
    }
}

#[test]
fn a_session_has_no_store_unless_it_says_so() {
    assert!(tools::Admit::workflows(&Plain).is_none());
    assert!(tools::Admit::workflows(&Session::new()).is_some());
}
