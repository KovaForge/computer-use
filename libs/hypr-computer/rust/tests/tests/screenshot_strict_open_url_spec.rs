//! #178 (178-5): a `screenshot` that isn't a boolean on `open_url` is bad
//! arguments and starts no browser. The other tools' are in
//! screenshot_strict_spec. Written from the spec alone; spec178/ says what
//! interface it assumes. The test passes with a SKIPPED note where no browser
//! is installed (and fails on CI), as open_url_spec's do.
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

use serde_json::{Value, json};

/// What is neither true, false nor null.
fn not_booleans() -> Vec<Value> {
    vec![
        json!("true"),
        json!("false"),
        json!("True"),
        json!("yes"),
        json!("1"),
        json!(""),
        json!(0),
        json!(1),
        json!(2.5),
        json!([]),
        json!([true]),
        json!({}),
        json!({"value": true}),
    ]
}

#[test]
fn a_bad_screenshot_on_open_url_starts_no_browser() {
    let mut a = spec26::Agent::start();
    if !a.has_browser() {
        return;
    }
    for bad in not_booleans() {
        let reply = a.shim.call(
            "open_url",
            json!({"url": "http://127.0.0.1:9/", "screenshot": bad}),
        );
        assert!(reply.is_error(), "screenshot {bad}: {}", reply.raw);
        assert!(
            reply.text().contains("screenshot"),
            "screenshot {bad}: {}",
            reply.raw
        );
    }
    assert!(
        a.browser.launches().is_empty(),
        "a call with a bad `screenshot` must not open anything: {:?}",
        a.browser.launches()
    );
}
