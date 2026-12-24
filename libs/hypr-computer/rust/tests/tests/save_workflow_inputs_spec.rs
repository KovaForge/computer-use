//! #206: `save_workflow` names and describes the inputs it makes, through
//! a new `inputs` argument; the stored document keeps each description, the
//! answer shows it, and the action log keeps only each named text's length.
//! Driven through `tools::Registry` with spec194's fake session and a real
//! store on a temporary folder. Written from the spec alone; spec206/ says
//! what interface it assumes.
#![forbid(unsafe_code)]

#[path = "../spec194/fake.rs"]
mod fake;
#[path = "../spec194/mod.rs"]
mod spec194;
#[path = "../spec206/mod.rs"]
mod spec206;

use std::path::PathBuf;

use fake::{Session, files_holding};
use serde_json::{Value, json};
use spec194::{BAD_DESCRIPTION, BAD_NAME, BOTH_FIXED_AND_SECRET, unmatched};
use spec206::{
    BAD_INPUTS_SHAPE, TOOL_SENTENCE, bad_input_description, bad_input_name, describe_inputs,
    input_fixed, input_two_kinds, input_unmatched, reserved_input_name, reserved_input_name_rule,
    same_name, same_text, valid_input_description, valid_input_name,
};
use tools::{Outcome, Registry};

// ---- The helpers' own rules ----

#[test]
fn input_names_and_descriptions_follow_the_rule() {
    for good in [
        "a", "number", "pdf_path", "a_1", "x9", "text_", "texts_1", "url_1a",
    ] {
        assert!(valid_input_name(good), "{good}");
    }
    assert!(valid_input_name(&"a".repeat(32)));
    for bad in ["", "Number", "1abc", "_a", "a-b", "a b", "é", "a.b"] {
        assert!(!valid_input_name(bad), "{bad}");
    }
    assert!(!valid_input_name(&"a".repeat(33)));
    for reserved in ["text_1", "url_2", "secret_10", "text_007"] {
        assert!(valid_input_name(reserved), "{reserved}");
        assert!(reserved_input_name_rule(reserved), "{reserved}");
    }
    for free in ["text_", "texts_1", "url_1a", "number"] {
        assert!(!reserved_input_name_rule(free), "{free}");
    }
    assert!(valid_input_description("the invoice number"));
    assert!(valid_input_description(&"d".repeat(120)));
    for bad in [
        "",
        "   ",
        "two\nlines",
        "tab\there",
        "d".repeat(121).as_str(),
    ] {
        assert!(!valid_input_description(bad), "{bad:?}");
    }
}

#[test]
fn inputs_are_shown_with_their_descriptions() {
    assert_eq!(describe_inputs(&[]), "none");
    assert_eq!(
        describe_inputs(&[
            ("number", "text", Some("the invoice number")),
            ("lines", "text", Some("the four body lines, one per line")),
            ("pdf_path", "text", Some("where to save the PDF")),
        ]),
        "number (text: \"the invoice number\"), lines (text: \"the four body lines, one per \
         line\"), pdf_path (text: \"where to save the PDF\")"
    );
    assert_eq!(
        describe_inputs(&[("site", "url", None), ("text_1", "text", None)]),
        "site (url), text_1 (text)"
    );
}

// ---- Saving with `inputs` ----

const NUMBER: &str = "hcInv0042";
const LINES: &str = "hcLineA\nhcLineB\nhcLineC\nhcLineD";
const PDF: &str = "/home/u/hcInvoice.pdf";

/// Types the invoice's three texts, with a Tab between the first two: four
/// steps.
async fn invoice(s: &Session) {
    s.ok("type", json!({ "text": NUMBER })).await;
    s.ok("key", json!({"keys": "Tab"})).await;
    s.ok("type", json!({ "text": LINES })).await;
    s.ok("type", json!({ "text": PDF })).await;
}

fn invoice_inputs() -> Value {
    json!([
        {"text": NUMBER, "name": "number", "description": "the invoice number"},
        {"text": LINES, "name": "lines", "description": "the four body lines, one per line"},
        {"text": PDF, "name": "pdf_path", "description": "where to save the PDF"},
    ])
}

/// The keys of each input in a stored document, in the file's order.
fn input_keys(document: &Value) -> Vec<Vec<String>> {
    document["inputs"]
        .as_array()
        .expect("inputs")
        .iter()
        .map(|i| i.as_object().expect("an object").keys().cloned().collect())
        .collect()
}

#[tokio::test]
async fn named_inputs_are_stored_with_their_descriptions() {
    let s = Session::new();
    invoice(&s).await;
    let text = s
        .save(json!({
            "name": "make-invoice",
            "description": "Write an invoice in Writer and export it as a PDF.",
            "inputs": invoice_inputs(),
        }))
        .await;

    let document = s.document("make-invoice");
    assert_eq!(
        document["inputs"],
        json!([
            {"name": "number", "kind": "text", "description": "the invoice number"},
            {"name": "lines", "kind": "text", "description": "the four body lines, one per line"},
            {"name": "pdf_path", "kind": "text", "description": "where to save the PDF"},
        ])
    );
    assert_eq!(
        input_keys(&document),
        vec![vec!["name", "kind", "description"]; 3],
        "a description comes after name and kind"
    );
    let slots: Vec<Value> = document["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|st| st["arguments"].clone())
        .collect();
    assert_eq!(
        slots,
        [
            json!({"text": {"input": "number"}}),
            json!({"keys": "Tab"}),
            json!({"text": {"input": "lines"}}),
            json!({"text": {"input": "pdf_path"}}),
        ]
    );
    assert_eq!(
        text,
        "saved workflow \"make-invoice\": 4 steps (session steps 1 to 4)\n\
         inputs: number (text: \"the invoice number\"), lines (text: \"the four body lines, one \
         per line\"), pdf_path (text: \"where to save the PDF\")"
    );
    for typed in [NUMBER, "hcLineA", "hcLineD", "hcInvoice"] {
        assert_eq!(
            files_holding(s.root.path(), typed),
            Vec::<PathBuf>::new(),
            "a named input still holds nothing of {typed:?}"
        );
        assert!(!text.contains(typed), "{text}");
    }
}

#[tokio::test]
async fn a_name_without_a_description_stores_none() {
    let s = Session::new();
    s.ok("type", json!({"text": "hcOnly1"})).await;
    let text = s
        .save(json!({
            "name": "w",
            "description": "Types one thing.",
            "inputs": [{"text": "hcOnly1", "name": "thing"}],
        }))
        .await;
    let document = s.document("w");
    assert_eq!(
        document["inputs"],
        json!([{"name": "thing", "kind": "text"}])
    );
    assert_eq!(input_keys(&document), [["name", "kind"]], "left out");
    assert_eq!(
        document["steps"][0]["arguments"],
        json!({"text": {"input": "thing"}})
    );
    assert!(text.ends_with("\ninputs: thing (text)"), "{text}");
}

#[tokio::test]
async fn urls_and_secrets_can_be_named_and_unnamed_ones_keep_their_names() {
    let s = Session::new();
    let (url, user, password) = ("https://example.com/hcLoginQ7", "hcUserW3", "hcPassZ8!");
    s.ok("open_url", json!({ "url": url })).await;
    s.ok("type", json!({ "text": user })).await;
    s.ok("key", json!({"keys": "Tab"})).await;
    s.ok("type", json!({ "text": password })).await;
    s.ok("open_url", json!({"url": "https://example.com/hcOtherR4"}))
        .await;
    let text = s
        .save(json!({
            "name": "sign-in",
            "description": "Signs in.",
            "secret": [password],
            "inputs": [
                {"text": password, "name": "password", "description": "the user's password"},
                {"text": url, "name": "site"},
            ],
        }))
        .await;

    let document = s.document("sign-in");
    assert_eq!(
        document["inputs"],
        json!([
            {"name": "site", "kind": "url"},
            {"name": "text_1", "kind": "text"},
            {"name": "password", "kind": "secret", "description": "the user's password"},
            {"name": "url_2", "kind": "url"},
        ]),
        "named ones in the order of first use; the unnamed keep today's names"
    );
    let slots: Vec<Value> = document["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|st| st["arguments"].clone())
        .collect();
    assert_eq!(
        slots,
        [
            json!({"url": {"input": "site"}}),
            json!({"text": {"input": "text_1"}}),
            json!({"keys": "Tab"}),
            json!({"text": {"input": "password"}}),
            json!({"url": {"input": "url_2"}}),
        ]
    );
    assert!(
        text.ends_with(
            "\ninputs: site (url), text_1 (text), password (secret: \"the user's password\"), \
             url_2 (url)"
        ),
        "{text}"
    );
    for typed in [password, user, "hcLoginQ7", "hcOtherR4"] {
        assert_eq!(
            files_holding(s.root.path(), typed),
            Vec::<PathBuf>::new(),
            "{typed:?}"
        );
        assert!(!text.contains(typed), "{text}");
    }
    let logged = Value::Object(s.last_logged("save_workflow").arguments.unwrap());
    assert!(!logged.to_string().contains(password), "{logged}");
}

/// "Numbered as today": an unnamed input's number counts every input of its
/// kind before it, named or not, so naming the second of three texts leaves
/// the third `text_3`.
#[tokio::test]
async fn naming_one_input_doesnt_renumber_the_others() {
    let s = Session::new();
    for typed in ["hcA1", "hcB2", "hcC3"] {
        s.ok("type", json!({ "text": typed })).await;
    }
    s.ok("open_url", json!({"url": "https://example.com/hcU1"}))
        .await;
    s.ok("open_url", json!({"url": "https://example.com/hcU2"}))
        .await;
    s.save(json!({
        "name": "w",
        "description": "Three texts and two pages.",
        "inputs": [
            {"text": "hcB2", "name": "middle"},
            {"text": "https://example.com/hcU1", "name": "first_page"},
        ],
    }))
    .await;
    assert_eq!(
        s.document("w")["inputs"],
        json!([
            {"name": "text_1", "kind": "text"},
            {"name": "middle", "kind": "text"},
            {"name": "text_3", "kind": "text"},
            {"name": "first_page", "kind": "url"},
            {"name": "url_2", "kind": "url"},
        ])
    );
}

#[tokio::test]
async fn one_name_covers_every_slot_with_that_text() {
    let s = Session::new();
    s.ok("type", json!({"text": "hcSame"})).await;
    s.ok("type", json!({"text": "hcOther"})).await;
    s.ok("type", json!({"text": "hcSame"})).await;
    s.save(json!({
        "name": "w",
        "description": "Repeats.",
        "inputs": [{"text": "hcSame", "name": "code", "description": "the code"}],
    }))
    .await;
    let document = s.document("w");
    let texts: Vec<Value> = document["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|st| st["arguments"]["text"].clone())
        .collect();
    assert_eq!(
        texts,
        [
            json!({"input": "code"}),
            json!({"input": "text_2"}),
            json!({"input": "code"}),
        ]
    );
    assert_eq!(
        document["inputs"],
        json!([
            {"name": "code", "kind": "text", "description": "the code"},
            {"name": "text_2", "kind": "text"},
        ])
    );
}

#[tokio::test]
async fn an_empty_inputs_is_no_inputs() {
    let s = Session::new();
    s.ok("type", json!({"text": "hcT"})).await;
    let text = s
        .save(json!({"name": "w", "description": "d", "inputs": []}))
        .await;
    assert_eq!(
        s.document("w")["inputs"],
        json!([{"name": "text_1", "kind": "text"}])
    );
    assert!(text.ends_with("\ninputs: text_1 (text)"), "{text}");
}

/// Named inputs count toward an unnamed one's number: naming the first
/// text makes the next unnamed text `text_2`.
#[tokio::test]
async fn named_inputs_count_toward_the_unnamed_numbers() {
    let s = Session::new();
    s.ok("type", json!({"text": "hcFirst"})).await;
    s.ok("type", json!({"text": "hcSecond"})).await;
    s.save(json!({
        "name": "w",
        "description": "d",
        "inputs": [{"text": "hcFirst", "name": "number"}],
    }))
    .await;
    assert_eq!(
        s.document("w")["inputs"],
        json!([
            {"name": "number", "kind": "text"},
            {"name": "text_2", "kind": "text"},
        ])
    );
}

/// A secret typed and also opened is one secret input, so one name covers
/// it.
#[tokio::test]
async fn a_secret_typed_and_opened_can_be_named() {
    let s = Session::new();
    let both = "https://example.com/hcSecretPageK2";
    s.ok("type", json!({ "text": both })).await;
    s.ok("open_url", json!({ "url": both })).await;
    let text = s
        .save(json!({
            "name": "w",
            "description": "d",
            "secret": [both],
            "inputs": [{"text": both, "name": "private_page"}],
        }))
        .await;
    let document = s.document("w");
    assert_eq!(
        document["inputs"],
        json!([{"name": "private_page", "kind": "secret"}])
    );
    assert_eq!(
        document["steps"][0]["arguments"],
        json!({"text": {"input": "private_page"}})
    );
    assert_eq!(
        document["steps"][1]["arguments"],
        json!({"url": {"input": "private_page"}})
    );
    assert!(files_holding(s.root.path(), "hcSecretPageK2").is_empty());
    assert!(text.ends_with("\ninputs: private_page (secret)"), "{text}");
}

/// A `null` `inputs`, or a `null` item `description`, is as if it weren't
/// given.
#[tokio::test]
async fn null_inputs_and_null_descriptions_are_absent() {
    let s = Session::new();
    s.ok("type", json!({"text": "hcT"})).await;
    let text = s
        .save(json!({"name": "w", "description": "d", "inputs": null}))
        .await;
    assert_eq!(
        s.document("w")["inputs"],
        json!([{"name": "text_1", "kind": "text"}])
    );
    assert!(text.ends_with("\ninputs: text_1 (text)"), "{text}");

    let text = s
        .save(json!({
            "name": "w",
            "description": "d",
            "inputs": [{"text": "hcT", "name": "thing", "description": null}],
        }))
        .await;
    let document = s.document("w");
    assert_eq!(
        document["inputs"],
        json!([{"name": "thing", "kind": "text"}])
    );
    assert_eq!(input_keys(&document), [["name", "kind"]]);
    assert!(text.ends_with("\ninputs: thing (text)"), "{text}");
}

#[tokio::test]
async fn the_longest_name_and_description_are_taken() {
    let s = Session::new();
    s.ok("type", json!({"text": "hcT"})).await;
    let (name, description) = ("n".repeat(32), "d".repeat(120));
    s.save(json!({
        "name": "w",
        "description": "d",
        "inputs": [{"text": "hcT", "name": name, "description": description}],
    }))
    .await;
    assert_eq!(
        s.document("w")["inputs"],
        json!([{"name": name, "kind": "text", "description": description}])
    );
}

// ---- Errors ----

/// The session every error test saves from: two typed texts, a page, and
/// the same string typed and opened.
async fn session_for_errors() -> Session {
    let s = Session::new();
    s.ok("type", json!({"text": "one"})).await;
    s.ok("type", json!({"text": "two"})).await;
    s.ok("open_url", json!({"url": "https://example.com/page"}))
        .await;
    s.ok("type", json!({"text": "https://example.com/both"}))
        .await;
    s.ok("open_url", json!({"url": "https://example.com/both"}))
        .await;
    s
}

fn with_inputs(inputs: Value) -> Value {
    json!({"name": "w", "description": "d", "inputs": inputs})
}

/// After every refusal: nothing was written, and every save was logged as
/// invalid.
#[track_caller]
fn assert_nothing_saved(s: &Session) {
    assert!(s.entries().is_empty(), "{:?}", s.entries());
    assert!(
        s.logged()
            .iter()
            .filter(|l| l.tool == "save_workflow")
            .all(|l| l.result == Outcome::Invalid)
    );
}

#[tokio::test]
async fn inputs_that_arent_a_list_of_named_texts_are_refused() {
    let s = session_for_errors().await;
    for bad in [
        json!("one"),
        json!({}),
        json!(1),
        json!([1]),
        json!([null]),
        json!(["one"]),
        json!([{"text": "one"}]),
        json!([{"name": "first"}]),
        json!([{"text": 1, "name": "first"}]),
        json!([{"text": "one", "name": 5}]),
        json!([{"text": "one", "name": null}]),
        json!([{"text": "one", "name": "first"}, {"text": "two"}]),
    ] {
        assert_eq!(
            s.invalid(with_inputs(bad.clone())).await,
            BAD_INPUTS_SHAPE,
            "inputs {bad}"
        );
    }
    assert_nothing_saved(&s);
}

#[tokio::test]
async fn bad_and_reserved_names_are_refused_by_item() {
    let s = session_for_errors().await;
    for bad in ["", "Number", "1abc", "_a", "a-b", "a b", "é", "a.b"]
        .map(str::to_owned)
        .into_iter()
        .chain(["a".repeat(33)])
    {
        assert_eq!(
            s.invalid(with_inputs(json!([
                {"text": "one", "name": "first"},
                {"text": "two", "name": bad},
            ])))
            .await,
            bad_input_name(2),
            "name {bad:?}"
        );
    }
    for reserved in ["text_1", "url_2", "secret_10", "text_007", "text_9"] {
        assert_eq!(
            s.invalid(with_inputs(json!([{"text": "one", "name": reserved}])))
                .await,
            reserved_input_name(1),
            "name {reserved:?}"
        );
    }
    assert_nothing_saved(&s);
}

#[tokio::test]
async fn names_that_only_resemble_reserved_ones_are_taken() {
    let s = session_for_errors().await;
    s.save(with_inputs(json!([
        {"text": "one", "name": "texts_1"},
        {"text": "two", "name": "url_1a"},
        {"text": "https://example.com/page", "name": "secret_page"},
    ])))
    .await;
    let names: Vec<Value> = s.document("w")["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].clone())
        .collect();
    assert_eq!(
        names[..3],
        [json!("texts_1"), json!("url_1a"), json!("secret_page")]
    );
}

#[tokio::test]
async fn bad_descriptions_are_refused_by_item() {
    let s = session_for_errors().await;
    for bad in [
        "",
        "   ",
        "two\nlines",
        "tab\there",
        "d".repeat(121).as_str(),
    ] {
        assert_eq!(
            s.invalid(with_inputs(json!([
                {"text": "one", "name": "first", "description": "fine"},
                {"text": "two", "name": "second", "description": bad},
            ])))
            .await,
            bad_input_description(2),
            "description {bad:?}"
        );
    }
    assert_nothing_saved(&s);
}

#[tokio::test]
async fn texts_that_are_no_input_are_refused_by_item() {
    let s = session_for_errors().await;
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "one", "name": "first"},
            {"text": "hcNoSuchText", "name": "second"},
        ])))
        .await,
        input_unmatched(2)
    );
    assert_eq!(
        s.invalid(with_inputs(json!([{"text": "ONE", "name": "first"}])))
            .await,
        input_unmatched(1),
        "matched exactly, case and all"
    );
    assert_eq!(
        s.invalid(json!({
            "name": "w", "description": "d", "from_step": 2,
            "inputs": [{"text": "one", "name": "first"}],
        }))
        .await,
        input_unmatched(1),
        "only the steps saved count"
    );
    assert_eq!(
        input_unmatched(2),
        "item 2 of `inputs` matches no typed text or URL in the steps saved"
    );
    assert_eq!(
        s.invalid(json!({
            "name": "w", "description": "d", "fixed": ["two"],
            "inputs": [{"text": "one", "name": "first"}, {"text": "two", "name": "second"}],
        }))
        .await,
        input_fixed(2)
    );
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "https://example.com/both", "name": "both"},
        ])))
        .await,
        input_two_kinds(1)
    );
    assert_nothing_saved(&s);
}

#[tokio::test]
async fn two_items_with_the_same_text_or_name_are_refused() {
    let s = session_for_errors().await;
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "one", "name": "first"},
            {"text": "two", "name": "second"},
            {"text": "one", "name": "third"},
        ])))
        .await,
        same_text(1, 3)
    );
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "one", "name": "first"},
            {"text": "two", "name": "same"},
            {"text": "https://example.com/page", "name": "same"},
        ])))
        .await,
        same_name(2, 3)
    );
    assert_eq!(
        same_name(2, 3),
        "items 2 and 3 of `inputs` have the same name"
    );
    assert_nothing_saved(&s);
}

#[tokio::test]
async fn items_are_checked_in_order_after_the_other_arguments() {
    let s = session_for_errors().await;
    // Item 1's error comes before item 2's, whatever they are.
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "hcNoSuchText", "name": "first"},
            {"text": "two", "name": "Bad"},
        ])))
        .await,
        input_unmatched(1)
    );
    // The shape of every item is checked before any item's own checks.
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "hcNoSuchText", "name": "Bad"},
            {"text": "two"},
        ])))
        .await,
        BAD_INPUTS_SHAPE
    );
    // Within an item, the spec's order.
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "hcNoSuchText", "name": "Bad", "description": ""},
        ])))
        .await,
        bad_input_name(1)
    );
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "hcNoSuchText", "name": "text_1", "description": ""},
        ])))
        .await,
        reserved_input_name(1)
    );
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "hcNoSuchText", "name": "first", "description": ""},
        ])))
        .await,
        bad_input_description(1)
    );
    assert_eq!(
        s.invalid(json!({
            "name": "w", "description": "d", "fixed": ["one"],
            "inputs": [{"text": "one", "name": "first"}],
        }))
        .await,
        input_fixed(1)
    );
    // A repeat is reported on reaching the later item: after that item's own
    // checks, the same text before the same name, and before a later item's
    // error.
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "one", "name": "first"},
            {"text": "one", "name": "Bad"},
        ])))
        .await,
        bad_input_name(2)
    );
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "one", "name": "first"},
            {"text": "one", "name": "first"},
        ])))
        .await,
        same_text(1, 2)
    );
    assert_eq!(
        s.invalid(with_inputs(json!([
            {"text": "one", "name": "first"},
            {"text": "two", "name": "first"},
            {"text": "hcNoSuchText", "name": "third"},
        ])))
        .await,
        same_name(1, 2)
    );
    let bad_item = json!([{"text": "one", "name": "Bad"}]);
    // The workflow's own arguments, `fixed` and `secret` come first.
    assert_eq!(
        s.invalid(json!({"name": "-w", "description": "d", "inputs": bad_item}))
            .await,
        BAD_NAME
    );
    assert_eq!(
        s.invalid(json!({"name": "w", "description": "", "inputs": bad_item}))
            .await,
        BAD_DESCRIPTION
    );
    assert_eq!(
        s.invalid(json!({"name": "w", "description": "d", "fixed": 3, "inputs": bad_item}))
            .await,
        "`fixed` must be a list of strings"
    );
    assert_eq!(
        s.invalid(json!({
            "name": "w", "description": "d",
            "fixed": ["one"], "secret": ["one"], "inputs": bad_item,
        }))
        .await,
        BOTH_FIXED_AND_SECRET
    );
    assert_eq!(
        s.invalid(json!({
            "name": "w", "description": "d", "secret": ["hcNoSuchText"], "inputs": "x",
        }))
        .await,
        unmatched("secret", 1)
    );
    assert_nothing_saved(&s);
}

#[tokio::test]
async fn a_refused_inputs_leaves_the_saved_workflow_as_it_was() {
    let s = session_for_errors().await;
    s.save(json!({"name": "w", "description": "Kept."})).await;
    let before = s.document("w");
    let files = s.files("w");
    s.invalid(json!({
        "name": "w", "description": "Lost.",
        "inputs": [{"text": "one", "name": "text_1"}],
    }))
    .await;
    assert_eq!(s.document("w"), before);
    assert_eq!(s.files("w"), files);
}

// ---- The action log ----

#[tokio::test]
async fn the_log_keeps_names_and_descriptions_but_only_each_texts_length() {
    let s = Session::new();
    invoice(&s).await;
    s.save(json!({
        "name": "make-invoice",
        "description": "Invoices.",
        "inputs": [
            {"text": NUMBER, "name": "number", "description": "the invoice number"},
            {"text": LINES, "name": "lines"},
        ],
    }))
    .await;
    let logged = s.last_logged("save_workflow");
    assert_eq!(logged.result, Outcome::Ok);
    let arguments = Value::Object(logged.arguments.expect("its arguments"));
    let items = arguments["inputs"].as_array().expect("a list").clone();
    assert_eq!(items.len(), 2, "{arguments}");
    assert_eq!(
        items[0]["text"],
        json!({"characters": NUMBER.chars().count()})
    );
    assert_eq!(items[0]["name"], json!("number"));
    assert_eq!(items[0]["description"], json!("the invoice number"));
    assert_eq!(
        items[1]["text"],
        json!({"characters": LINES.chars().count()})
    );
    assert_eq!(items[1]["name"], json!("lines"));
    assert!(
        items[1].get("description").is_none_or(Value::is_null),
        "{arguments}"
    );
    // As `type` logs its text.
    let typed = s
        .logged()
        .into_iter()
        .find(|l| l.tool == "type")
        .expect("type is logged");
    assert_eq!(
        items[0]["text"],
        Value::Object(typed.arguments.unwrap())["text"]
    );
    let flat = arguments.to_string();
    for typed in [NUMBER, "hcLineA", "hcLineD"] {
        assert!(!flat.contains(typed), "{flat}");
    }
}

#[tokio::test]
async fn a_refused_save_logs_no_named_text_either() {
    let s = Session::new();
    s.ok("type", json!({"text": "hcLoggedA1"})).await;
    s.ok("type", json!({"text": "hcLoggedB2"})).await;
    for refused in [
        json!([{"text": "hcLoggedA1", "name": "Bad"}]),
        json!([{"text": "hcLoggedA1", "name": "a"}, {"text": "hcLoggedA1", "name": "b"}]),
        json!([{"text": "hcLoggedNoneC3", "name": "c"}]),
        json!([{"text": "hcLoggedB2", "name": "text_1"}]),
        json!([{"text": "hcLoggedA1", "name": "a", "description": ""}]),
    ] {
        s.invalid(with_inputs(refused.clone())).await;
        let logged = s.last_logged("save_workflow");
        assert_eq!(logged.result, Outcome::Invalid);
        let flat = Value::Object(logged.arguments.expect("its arguments")).to_string();
        for typed in ["hcLoggedA1", "hcLoggedB2", "hcLoggedNoneC3"] {
            assert!(!flat.contains(typed), "{refused}: {flat}");
        }
    }
}

// ---- The tool's schema and description ----

#[test]
fn the_schema_takes_inputs_and_the_description_asks_for_names() {
    let spec = Registry::builtin()
        .list()
        .into_iter()
        .find(|t| t.name == "save_workflow")
        .expect("save_workflow is a tool");
    assert!(
        spec.description.contains(TOOL_SENTENCE),
        "the description says {TOOL_SENTENCE:?}: {}",
        spec.description
    );
    let schema = Value::Object(spec.input_schema);
    let inputs = &schema["properties"]["inputs"];
    assert_eq!(inputs["type"], json!("array"), "{schema}");
    let required: Vec<&str> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!required.contains(&"inputs"), "inputs is optional");
    let said = inputs["description"].as_str().unwrap_or_default();
    for word in ["text_1", "url_1", "name", "description"] {
        assert!(
            said.contains(word),
            "inputs' description says {word:?}: {said:?}"
        );
    }
}

#[test]
fn the_reference_documents_inputs() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/reference.md");
    let reference = std::fs::read_to_string(&path).unwrap();
    let at = reference
        .find("save_workflow")
        .expect("docs/reference.md has a save_workflow entry");
    assert!(
        reference[at..].contains("`inputs`"),
        "its save_workflow entry documents `inputs`"
    );
}
