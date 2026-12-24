//! #206: a workflow's named, described inputs as `run_workflow` sees them:
//! listed with their descriptions, filled in by name when replayed, older
//! workflows without descriptions still read, and a bad stored description
//! makes the workflow unreadable. Driven through `tools::Registry` with
//! spec195's fake session and a real store on a temporary folder. Written
//! from the spec alone; spec206/ says what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec195/mod.rs"]
mod spec195;
#[path = "../spec206/mod.rs"]
mod spec206;

use ports::Action;
use serde_json::{Value, json};
use spec195::fake::{Did, Event, Session};
use spec195::{
    LISTING_HEADER, document, done, files, listing, missing_inputs, unknown_inputs, unreadable,
};
use spec206::{Shown, bad_stored_description, describe_inputs};
use tools::{CallError, Content, Outcome, Registry, ToolOutput};

fn texts(out: &ToolOutput) -> Vec<&str> {
    out.content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.as_str()),
            Content::Image(_) => None,
        })
        .collect()
}

/// `run_workflow`'s description with no session, less the listing of none.
fn fixed_text() -> String {
    let description = Registry::builtin()
        .list()
        .into_iter()
        .find(|t| t.name == "run_workflow")
        .expect("run_workflow is a tool")
        .description
        .to_string();
    let none = listing(&[]);
    assert!(description.ends_with(&none), "{description:?}");
    description[..description.len() - none.len()].to_owned()
}

/// The listing of workflows (name, description, inputs), sorted by name.
fn listed(workflows: &[(&str, &str, &[Shown<'_>])]) -> String {
    let mut text = format!("\n\n{LISTING_HEADER}");
    for (name, description, inputs) in workflows {
        let inputs = if inputs.is_empty() {
            "No inputs.".to_owned()
        } else {
            format!("Inputs: {}.", describe_inputs(inputs))
        };
        let description = serde_json::to_string(description).unwrap();
        text.push_str(&format!("\n- {name}: {description} {inputs}"));
    }
    text
}

fn typed(text: &str) -> Did {
    Did::Act(Action::Type(text.to_owned()))
}

const INVOICE: &str = "Write an invoice in Writer and export it as a PDF.";

fn invoice_inputs() -> [Shown<'static>; 3] {
    [
        ("number", "text", Some("the invoice number")),
        ("lines", "text", Some("the four body lines, one per line")),
        ("pdf_path", "text", Some("where to save the PDF")),
    ]
}

/// Types the invoice's three texts through the guard and saves them as
/// `make-invoice`, naming and describing each.
async fn save_invoice(s: &Session) {
    for text in ["INV-1", "a\nb\nc\nd", "/tmp/one.pdf"] {
        let out = s.call("type", json!({ "text": text })).await.unwrap();
        assert!(!out.is_error, "{out:?}");
    }
    let out = s
        .call(
            "save_workflow",
            json!({
                "name": "make-invoice",
                "description": INVOICE,
                "inputs": [
                    {"text": "INV-1", "name": "number", "description": "the invoice number"},
                    {"text": "a\nb\nc\nd", "name": "lines",
                     "description": "the four body lines, one per line"},
                    {"text": "/tmp/one.pdf", "name": "pdf_path",
                     "description": "where to save the PDF"},
                ],
            }),
        )
        .await
        .expect("save_workflow takes `inputs`");
    assert!(!out.is_error, "{out:?}");
}

#[tokio::test]
async fn the_listing_shows_each_input_with_its_description() {
    let s = Session::new();
    save_invoice(&s).await;
    assert_eq!(
        s.description(),
        fixed_text() + &listed(&[("make-invoice", INVOICE, &invoice_inputs())])
    );
    assert!(
        s.description().ends_with(
            "\n- make-invoice: \"Write an invoice in Writer and export it as a PDF.\" Inputs: \
             number (text: \"the invoice number\"), lines (text: \"the four body lines, one \
             per line\"), pdf_path (text: \"where to save the PDF\")."
        ),
        "the spec's example line"
    );
}

#[tokio::test]
async fn a_replay_fills_in_the_named_inputs() {
    let s = Session::new();
    save_invoice(&s).await;
    let before = s.screen.done().len();
    let out = s
        .run(
            "make-invoice",
            json!({"number": "INV-2", "lines": "w\nx\ny\nz", "pdf_path": "/tmp/two.pdf"}),
        )
        .await
        .expect("a result");
    assert!(!out.is_error, "{out:?}");
    assert_eq!(texts(&out)[0], done(3));
    assert_eq!(
        s.screen.done()[before..],
        [typed("INV-2"), typed("w\nx\ny\nz"), typed("/tmp/two.pdf")]
    );
}

#[tokio::test]
async fn the_named_inputs_are_the_ones_a_run_needs() {
    let s = Session::new();
    save_invoice(&s).await;
    assert_eq!(
        s.run("make-invoice", json!({"text_1": "x"})).await,
        Err(CallError::InvalidArguments(unknown_inputs(
            "make-invoice",
            &["text_1"]
        )))
    );
    assert_eq!(
        s.run("make-invoice", json!({"lines": "x"})).await,
        Err(CallError::InvalidArguments(missing_inputs(
            "make-invoice",
            &["number", "pdf_path"]
        )))
    );
}

/// A stored document with one input described and one not.
fn described(description: Value) -> Value {
    let mut doc = document(
        "w",
        &[("who", "text"), ("site", "url")],
        &[
            ("open_url", json!({"url": {"input": "site"}}), None),
            ("type", json!({"text": {"input": "who"}}), None),
        ],
    );
    doc["inputs"][0]["description"] = description;
    doc
}

#[tokio::test]
async fn a_stored_description_is_read_and_listed() {
    let s = Session::new();
    s.put("w", files(&described(json!("the user's name")), vec![]));
    assert_eq!(
        s.description(),
        fixed_text()
            + &listed(&[(
                "w",
                "Does w.",
                &[
                    ("who", "text", Some("the user's name")),
                    ("site", "url", None)
                ]
            )])
    );
    let out = s
        .run("w", json!({"who": "ada", "site": "https://example.com/"}))
        .await
        .expect("a result");
    assert!(!out.is_error, "{out:?}");
    assert_eq!(texts(&out)[0], done(2));
    assert_eq!(s.screen.done()[1], typed("ada"));
}

#[tokio::test]
async fn a_workflow_saved_before_descriptions_still_reads() {
    let s = Session::new();
    let doc = document(
        "old",
        &[("text_1", "text"), ("secret_1", "secret")],
        &[
            ("type", json!({"text": {"input": "text_1"}}), None),
            ("type", json!({"text": {"input": "secret_1"}}), None),
        ],
    );
    s.put("old", files(&doc, vec![]));
    assert_eq!(
        s.description(),
        fixed_text()
            + &listed(&[(
                "old",
                "Does old.",
                &[("text_1", "text", None), ("secret_1", "secret", None)]
            )])
    );
    let out = s
        .run("old", json!({"text_1": "a", "secret_1": "b"}))
        .await
        .expect("a result");
    assert!(!out.is_error, "{out:?}");
    assert_eq!(s.screen.done(), [typed("a"), typed("b")]);
}

#[tokio::test]
async fn a_bad_stored_description_makes_the_workflow_unreadable() {
    for bad in [
        json!(""),
        json!("   "),
        json!("two\nlines"),
        json!("tab\there"),
        json!("d".repeat(121)),
        json!(5),
        json!(null),
        json!(["the user's name"]),
    ] {
        let s = Session::new();
        let mut doc = described(json!("fine"));
        doc["inputs"][1]["description"] = bad.clone();
        s.put("w", files(&doc, vec![]));
        let out = s
            .run("w", json!({"who": "ada", "site": "https://example.com/"}))
            .await;
        match &out {
            Ok(out) => {
                assert!(out.is_error, "{bad}: {out:?}");
                assert_eq!(
                    texts(out),
                    [unreadable("w") + &bad_stored_description(2)],
                    "{bad}"
                );
            }
            Err(e) => panic!("{bad}: a failed call, not {e}"),
        }
        assert!(
            s.screen.events().iter().all(|e| *e == Event::Look),
            "{bad}: nothing ran: {:?}",
            s.screen.done()
        );
        assert!(s.screen.done().is_empty(), "{bad}");
        let logged = s.logged();
        assert_eq!(s.logged_tools(), ["run_workflow"], "{bad}");
        assert_eq!(logged[0].result, Outcome::Error, "{bad}");
        assert_eq!(
            s.description(),
            fixed_text() + &listing(&[]),
            "{bad}: an unreadable workflow isn't listed"
        );
    }
    assert_eq!(bad_stored_description(2), "input 2 has a bad description");
}

#[tokio::test]
async fn the_longest_stored_description_reads() {
    let s = Session::new();
    let longest = "d".repeat(120);
    s.put("w", files(&described(json!(longest)), vec![]));
    let out = s
        .run("w", json!({"who": "ada", "site": "https://example.com/"}))
        .await
        .expect("a result");
    assert!(!out.is_error, "{out:?}");
}
