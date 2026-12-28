//! End-to-end and unit-level black-box specs for searchable & paginated
//! `read_screen` and `aria-modal` / `<dialog>` parity:
//! - Optional `find`, `context`, `offset`, `max_chars` parameters on `read_screen`
//! - UTF-8-safe slicing and `[showing chars X..Y of Z; pass find or offset to read more]` footer
//! - Exact preservation of short-screen output with `{}` (no footer noise)
//! - `aria-modal="true"` and top-layer `<dialog>` filtering in `read_screen` (parity with `controls`)
//! - Password exclusion (including against `find`)
//! - 500-row table search & pagination past 16 KB
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

use std::sync::Arc;

use ports::{
    Action, AppCommand, BoxFuture, Launched, Png, ReadTextQuery, Screen, ScreenError,
    apply_read_text_query,
};
use serde_json::{Map, Value, json};
use spec26::Agent;
use spec26::web::Page;
use tools::{Admit, CallError, Content, Registry, ToolOutput};

// ---------------------------------------------------------------------------
// In-process mock Screen & Admit for deterministic `read_screen` tool tests
// ---------------------------------------------------------------------------

struct TextScreen {
    text: Option<String>,
}

impl TextScreen {
    fn with_text(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
        }
    }

    fn empty() -> Self {
        Self { text: None }
    }
}

impl Screen for TextScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async { Ok(Png(Vec::new())) })
    }

    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }

    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Ok(Launched::Window { pid: 1 }) })
    }

    fn read_text(&self) -> BoxFuture<'_, Result<Option<String>, ScreenError>> {
        let text = self.text.clone();
        Box::pin(async move { Ok(text) })
    }
}

struct MockSession {
    screen: Arc<TextScreen>,
}

impl MockSession {
    fn with_text(text: impl Into<String>) -> Self {
        Self {
            screen: Arc::new(TextScreen::with_text(text)),
        }
    }

    fn empty() -> Self {
        Self {
            screen: Arc::new(TextScreen::empty()),
        }
    }
}

impl Admit for MockSession {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        let screen = self.screen.clone() as Arc<dyn Screen>;
        Box::pin(async move { Ok(screen) })
    }
}

fn call_read_screen(session: &MockSession, args: Value) -> Result<ToolOutput, CallError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let map: Map<String, Value> = args.as_object().cloned().unwrap_or_default();
    rt.block_on(Registry::builtin().call(session, "read_screen", map))
}

fn first_text(output: &ToolOutput) -> &str {
    output
        .content
        .iter()
        .find_map(|c| match c {
            Content::Text(s) => Some(s.as_str()),
            Content::Image(_) => None,
        })
        .unwrap_or("")
}

// ---------------------------------------------------------------------------
// Fast in-process black-box tests (`ports` + `tools`)
// ---------------------------------------------------------------------------

#[test]
fn read_screen_schema_exposes_search_and_pagination_and_stays_read_only() {
    let registry = Registry::builtin();
    assert!(
        registry.only_reads("read_screen"),
        "read_screen must stay Effect::Look (readOnlyHint: true)"
    );
    let spec = registry
        .list()
        .into_iter()
        .find(|t| t.name == "read_screen")
        .expect("read_screen registered");
    let props = spec.input_schema["properties"]
        .as_object()
        .expect("read_screen schema has properties");

    assert_eq!(props["find"]["type"], json!("string"));

    assert_eq!(props["context"]["type"], json!("integer"));
    assert_eq!(props["context"]["minimum"], json!(0));
    assert_eq!(props["context"]["maximum"], json!(10));
    assert_eq!(props["context"]["default"], json!(2));

    assert_eq!(props["offset"]["type"], json!("integer"));
    assert_eq!(props["offset"]["minimum"], json!(0));
    assert_eq!(props["offset"]["default"], json!(0));

    assert_eq!(props["max_chars"]["type"], json!("integer"));
    assert_eq!(props["max_chars"]["minimum"], json!(500));
    assert_eq!(props["max_chars"]["maximum"], json!(32_000));
    assert_eq!(props["max_chars"]["default"], json!(16_000));
}

#[test]
fn read_screen_preserves_short_text_without_footer() {
    let body = "Dashboard\nRevenue: $42,000\nStatus: Healthy";
    let session = MockSession::with_text(body);
    let out = call_read_screen(&session, json!({})).unwrap();
    assert!(!out.is_error);
    assert_eq!(first_text(&out), body);
    assert!(
        !first_text(&out).contains("[showing chars"),
        "short screen must not append pagination footer"
    );

    // No accessibility tree degrades cleanly.
    let empty = MockSession::empty();
    let out = call_read_screen(&empty, json!({"find": "anything"})).unwrap();
    assert!(!out.is_error);
    assert!(first_text(&out).contains("screenshot"));
}

#[test]
fn read_screen_find_context_merges_overlaps_and_reports_no_match() {
    let mut lines: Vec<String> = (0..15)
        .map(|i| format!("Line {i:02}: record alpha"))
        .collect();
    lines[3] = "Line 03: Target Alpha".to_owned();
    lines[5] = "Line 05: TARGET Beta".to_owned();
    lines[12] = "Line 12: target gamma".to_owned();
    let full = lines.join("\n");
    let session = MockSession::with_text(&full);

    // Default context=2: lines 3 and 5 overlap (1..=5 and 3..=7 -> merged 1..=7),
    // while line 12 (10..=14) is disjoint and separated by `---`.
    let out = call_read_screen(&session, json!({"find": "target"})).unwrap();
    assert!(!out.is_error);
    let text = first_text(&out);
    let expected = [
        "Line 01: record alpha",
        "Line 02: record alpha",
        "Line 03: Target Alpha",
        "Line 04: record alpha",
        "Line 05: TARGET Beta",
        "Line 06: record alpha",
        "Line 07: record alpha",
        "---",
        "Line 10: record alpha",
        "Line 11: record alpha",
        "Line 12: target gamma",
        "Line 13: record alpha",
        "Line 14: record alpha",
    ]
    .join("\n");
    assert_eq!(text, expected);

    // context=0 returns only matching lines, separated by `---` when non-adjacent.
    let zero = call_read_screen(&session, json!({"find": "target", "context": 0})).unwrap();
    assert!(!zero.is_error);
    assert_eq!(
        first_text(&zero),
        "Line 03: Target Alpha\n---\nLine 05: TARGET Beta\n---\nLine 12: target gamma"
    );

    // No match returns clear message.
    let miss = call_read_screen(&session, json!({"find": "does-not-exist"})).unwrap();
    assert!(!miss.is_error);
    assert_eq!(first_text(&miss), "No lines matching \"does-not-exist\".");
}

#[test]
fn read_screen_offset_and_max_chars_paginate_cleanly() {
    let lines: Vec<String> = (1..=120)
        .map(|i| format!("Row {i:03} | SKU-{i:03}-ABCD | Qty {i}"))
        .collect();
    let full = lines.join("\n");
    let total_chars = full.chars().count();
    assert!(total_chars > 2_000);

    let session = MockSession::with_text(&full);

    // Page 1: 0..600
    let p1 = call_read_screen(&session, json!({"offset": 0, "max_chars": 600})).unwrap();
    let t1 = first_text(&p1);
    let expected_footer_1 =
        format!("\n[showing chars 0..600 of {total_chars}; pass find or offset to read more]");
    assert!(
        t1.ends_with(&expected_footer_1),
        "unexpected page 1 footer: {t1}"
    );
    let body1 = t1.strip_suffix(&expected_footer_1).unwrap();
    assert_eq!(body1.chars().count(), 600);

    // Page 2: 600..1200
    let p2 = call_read_screen(&session, json!({"offset": 600, "max_chars": 600})).unwrap();
    let t2 = first_text(&p2);
    let expected_footer_2 =
        format!("\n[showing chars 600..1200 of {total_chars}; pass find or offset to read more]");
    assert!(
        t2.ends_with(&expected_footer_2),
        "unexpected page 2 footer: {t2}"
    );
    let body2 = t2.strip_suffix(&expected_footer_2).unwrap();
    assert_eq!(body2.chars().count(), 600);

    // Concatenating pages matches original text exactly.
    let prefix: String = full.chars().take(1_200).collect();
    assert_eq!(format!("{body1}{body2}"), prefix);

    // Offset past end returns footer cleanly without panicking.
    let past = call_read_screen(&session, json!({"offset": total_chars + 500})).unwrap();
    assert!(!past.is_error);
    assert_eq!(
        first_text(&past),
        format!(
            "[showing chars {total_chars}..{total_chars} of {total_chars}; pass find or offset to read more]"
        )
    );

    // `find` output that exceeds `max_chars` is capped with the footer.
    let big_find = call_read_screen(&session, json!({"find": "SKU-", "max_chars": 500})).unwrap();
    let tf = first_text(&big_find);
    assert!(
        tf.contains("[showing chars 0..500 of ")
            && tf.ends_with("; pass find or offset to read more]"),
        "long find result should include truncation footer: {tf}"
    );
}

#[test]
fn read_screen_utf8_boundaries_and_unicode_case_insensitive_search() {
    // Mix 4-byte emoji, 3-byte CJK, 2-byte accented, and ASCII characters.
    let unit = "🚀 CAFÉ 漢字 — €99.50 | résumé\n";
    let full = unit.repeat(40);
    let total_chars = full.chars().count();

    // Slice with odd char offsets and max_chars across multi-byte sequences.
    for offset in [
        0,
        1,
        2,
        3,
        7,
        13,
        total_chars.saturating_sub(5),
        total_chars,
    ] {
        let q = ReadTextQuery {
            find: None,
            context: 2,
            offset,
            max_chars: 11,
        };
        let out = apply_read_text_query(&full, &q);
        let expected_start = offset.min(total_chars);
        let expected_end = expected_start.saturating_add(11).min(total_chars);
        let expected_footer = format!(
            "[showing chars {expected_start}..{expected_end} of {total_chars}; pass find or offset to read more]"
        );
        assert!(
            out.ends_with(&expected_footer),
            "offset={offset} missing expected footer {expected_footer:?} in {out:?}"
        );
        let expected_slice: String = full
            .chars()
            .skip(expected_start)
            .take(expected_end - expected_start)
            .collect();
        if expected_slice.is_empty() {
            assert_eq!(out, expected_footer);
        } else {
            assert_eq!(out, format!("{expected_slice}\n{expected_footer}"));
        }
    }

    // Unicode case-insensitive search ("café" matches "CAFÉ").
    let session = MockSession::with_text("Header\n🚀 CAFÉ 漢字 — €99.50\nFooter");
    let found = call_read_screen(&session, json!({"find": "café", "context": 0})).unwrap();
    assert!(!found.is_error);
    assert_eq!(first_text(&found), "🚀 CAFÉ 漢字 — €99.50");
}

#[test]
fn read_screen_rejects_invalid_arguments() {
    let session = MockSession::with_text("Hello world");
    for bad in [
        json!({"find": 123}),
        json!({"context": -1}),
        json!({"context": 11}),
        json!({"context": 1.5}),
        json!({"context": "2"}),
        json!({"offset": -1}),
        json!({"offset": 2.5}),
        json!({"offset": "10"}),
        json!({"max_chars": 499}),
        json!({"max_chars": 32_001}),
        json!({"max_chars": "1000"}),
    ] {
        let err = call_read_screen(&session, bad.clone()).unwrap_err();
        assert!(
            matches!(err, CallError::InvalidArguments(_)),
            "expected InvalidArguments for {bad}, got {err:?}"
        );
    }

    // Whitespace-only `find` is treated as omitted.
    let out = call_read_screen(&session, json!({"find": "   "})).unwrap();
    assert!(!out.is_error);
    assert_eq!(first_text(&out), "Hello world");
}

// ---------------------------------------------------------------------------
// End-to-end Chromium tests (`aria-modal`, `<dialog>`, 500-row table, UTF-8, passwords)
// ---------------------------------------------------------------------------

#[test]
fn e2e_read_screen_aria_modal_and_native_dialog_filter_background_text() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/read-screen-modal",
        Page::html(
            r#"<!doctype html>
<html><head><title>Modal Parity</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>Main Workspace</h1>
  <p id="bg-text">BACKGROUND_OCCLUDED_SENTINEL_901</p>
  <button id="open-native" onclick="document.getElementById('native-dlg').showModal()">Open Native Dialog</button>

  <div id="aria-modal" role="dialog" aria-modal="true" aria-label="Terms Modal"
    style="position:fixed;inset:0;background:rgba(0,0,0,0.6);display:flex;align-items:center;justify-content:center;z-index:100">
    <div style="background:#fff;padding:24px;border-radius:8px">
      <h2>Terms Update</h2>
      <p>MODAL_ONLY_NOTICE_404</p>
      <button id="accept-btn" onclick="document.getElementById('aria-modal').remove()">Accept Terms</button>
    </div>
  </div>

  <dialog id="native-dlg" aria-label="Confirm Delete">
    <h2>Native Dialog Title</h2>
    <p>TOP_LAYER_DIALOG_TEXT_707</p>
    <button id="close-native" onclick="document.getElementById('native-dlg').close()">Close Native</button>
  </dialog>
</body></html>"#,
        ),
    );

    a.shim.open(&a.web.url("/read-screen-modal"));

    // 1. While aria-modal="true" is open, read_screen must return ONLY modal text.
    let while_aria = a.shim.call("read_screen", json!({}));
    assert!(!while_aria.is_error(), "{}", while_aria.raw);
    let aria_text = while_aria.text();
    assert!(
        aria_text.contains("MODAL_ONLY_NOTICE_404") && aria_text.contains("Accept Terms"),
        "expected modal content in read_screen:\n{aria_text}"
    );
    assert!(
        !aria_text.contains("BACKGROUND_OCCLUDED_SENTINEL_901")
            && !aria_text.contains("Main Workspace"),
        "read_screen leaked background text while aria-modal=\"true\" was open:\n{aria_text}"
    );

    // Even searching with `find` must not leak occluded background text.
    let find_bg = a.shim.call(
        "read_screen",
        json!({"find": "BACKGROUND_OCCLUDED_SENTINEL_901"}),
    );
    assert!(!find_bg.is_error(), "{}", find_bg.raw);
    assert!(
        find_bg.text().contains("No lines matching"),
        "read_screen(find) leaked occluded background text:\n{}",
        find_bg.text()
    );

    // 2. Dismiss aria-modal; background text reappears.
    let dismiss = a
        .shim
        .call("press_control", json!({"name": "Accept Terms"}));
    assert!(!dismiss.is_error(), "{}", dismiss.raw);

    let after_aria = a.shim.call("read_screen", json!({}));
    assert!(!after_aria.is_error(), "{}", after_aria.raw);
    let bg_text = after_aria.text();
    assert!(
        bg_text.contains("BACKGROUND_OCCLUDED_SENTINEL_901")
            && bg_text.contains("Main Workspace")
            && !bg_text.contains("MODAL_ONLY_NOTICE_404"),
        "background text should be readable after closing aria-modal:\n{bg_text}"
    );

    // 3. Open native top-layer <dialog>.showModal(); background text must be filtered out.
    let open_native = a
        .shim
        .call("press_control", json!({"name": "Open Native Dialog"}));
    assert!(!open_native.is_error(), "{}", open_native.raw);

    let while_native = a.shim.call("read_screen", json!({}));
    assert!(!while_native.is_error(), "{}", while_native.raw);
    let native_text = while_native.text();
    assert!(
        native_text.contains("TOP_LAYER_DIALOG_TEXT_707") && native_text.contains("Close Native"),
        "expected top-layer <dialog> text in read_screen:\n{native_text}"
    );
    assert!(
        !native_text.contains("BACKGROUND_OCCLUDED_SENTINEL_901"),
        "read_screen leaked background text while top-layer <dialog> was open:\n{native_text}"
    );

    // 4. Close native <dialog>; background text returns.
    let close_native = a
        .shim
        .call("press_control", json!({"name": "Close Native"}));
    assert!(!close_native.is_error(), "{}", close_native.raw);

    let after_native = a.shim.call("read_screen", json!({}));
    assert!(!after_native.is_error(), "{}", after_native.raw);
    assert!(
        after_native
            .text()
            .contains("BACKGROUND_OCCLUDED_SENTINEL_901")
            && !after_native.text().contains("TOP_LAYER_DIALOG_TEXT_707"),
        "background text should return after closing <dialog>:\n{}",
        after_native.text()
    );
}

#[test]
fn e2e_read_screen_500_row_table_search_and_pagination_past_16kb() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    let mut rows = String::new();
    for i in 1..=500 {
        rows.push_str(&format!(
            "<tr><td>Item {i:03}</td><td>CODE-{i:03}-OMEGA</td><td>Warehouse Section {i:03} Inventory Record Entry</td><td>${i}.00</td></tr>\n"
        ));
    }
    let html = format!(
        r#"<!doctype html>
<html><head><title>Inventory 500</title></head>
<body style="font-family:sans-serif;padding:16px;background:#fff;color:#111">
  <h1>Warehouse Inventory (500 Rows)</h1>
  <table>
    <thead><tr><th>Item</th><th>Code</th><th>Notes</th><th>Price</th></tr></thead>
    <tbody>
      {rows}
    </tbody>
  </table>
</body></html>"#
    );

    a.web.page("/table-500", Page::html(&html));
    a.shim.open(&a.web.url("/table-500"));

    // 1. Default read_screen({}) clips at 16,000 chars with footer (Item 450 is past 16 KB).
    let default_read = a.shim.call("read_screen", json!({}));
    assert!(!default_read.is_error(), "{}", default_read.raw);
    let default_text = default_read.text();
    assert!(
        default_text.contains("[showing chars 0..16000 of ")
            && default_text.ends_with("; pass find or offset to read more]"),
        "expected 16,000-char truncation footer on 500-row table; tail: {:?}",
        default_text.lines().last().unwrap_or("")
    );
    assert!(
        default_text.contains("Item 001") && !default_text.contains("CODE-450-OMEGA"),
        "Item 450 should lie beyond the first 16,000 chars"
    );

    // 2. Searching with `find` locates Item 450 past 16 KB in one call with surrounding context.
    let found = a
        .shim
        .call("read_screen", json!({"find": "item 450", "context": 3}));
    assert!(!found.is_error(), "{}", found.raw);
    let found_text = found.text();
    assert!(
        found_text.contains("Item 450")
            && found_text.contains("CODE-450-OMEGA")
            && found_text.contains("$450.00"),
        "read_screen(find=\"item 450\", context=3) should return row 450 and its code/price:\n{found_text}"
    );
    assert!(
        !found_text.contains("Item 001"),
        "find result should only include matching lines and context:\n{found_text}"
    );

    // 3. Missing search term returns clear message.
    let missing = a
        .shim
        .call("read_screen", json!({"find": "ITEM-999-MISSING"}));
    assert!(!missing.is_error(), "{}", missing.raw);
    assert!(
        missing.text().contains("No lines matching"),
        "expected No lines matching message, got:\n{}",
        missing.text()
    );

    // 4. Paginating past 16 KB with `offset` + `max_chars` returns content past char 16,000.
    let page2 = a
        .shim
        .call("read_screen", json!({"offset": 16_000, "max_chars": 2_000}));
    assert!(!page2.is_error(), "{}", page2.raw);
    let page2_text = page2.text();
    assert!(
        page2_text.contains("[showing chars 16000..18000 of "),
        "expected paginated footer for offset=16000, max_chars=2000:\n{page2_text}"
    );
    assert!(
        !page2_text.contains("Item 001"),
        "offset=16000 should skip the start of the table:\n{page2_text}"
    );
}

#[test]
fn e2e_read_screen_utf8_and_password_exclusion() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/utf8-and-secret",
        Page::html(
            r#"<!doctype html>
<html><head><meta charset="utf-8"><title>UTF-8 and Secret</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>🚀 Launch CAFÉ 漢字 — Résumé €120</h1>
  <p>Public note: café menu ready.</p>
  <label for="pw">Account Password</label>
  <input id="pw" type="password" value="UltraSecretPass99" />
  <label for="tok">API Key</label>
  <input id="tok" type="text" value="sk-live-secret-token-888" />
</body></html>"#,
        ),
    );

    a.shim.open(&a.web.url("/utf8-and-secret"));

    // 1. Default read_screen shows UTF-8 text and never exposes password/secret values.
    let all = a.shim.call("read_screen", json!({}));
    assert!(!all.is_error(), "{}", all.raw);
    let all_text = all.text();
    assert!(
        all_text.contains("🚀") && all_text.contains("漢字") && all_text.contains("CAFÉ"),
        "expected UTF-8 text in read_screen:\n{all_text}"
    );
    assert!(
        !all_text.contains("UltraSecretPass99") && !all_text.contains("sk-live-secret-token-888"),
        "read_screen leaked secret/password field value:\n{all_text}"
    );

    // 2. Searching for the secret value (or a prefix of it) must not match or leak it.
    let find_pw = a
        .shim
        .call("read_screen", json!({"find": "UltraSecretPass99"}));
    assert!(!find_pw.is_error(), "{}", find_pw.raw);
    assert_eq!(
        find_pw.text().trim(),
        "No lines matching \"UltraSecretPass99\".",
        "read_screen(find) must not match password values"
    );
    let find_prefix = a.shim.call("read_screen", json!({"find": "UltraSecret"}));
    assert!(!find_prefix.is_error(), "{}", find_prefix.raw);
    assert!(
        find_prefix.text().contains("No lines matching") && !find_prefix.text().contains("Pass99"),
        "read_screen(find) with secret prefix must not leak password value:\n{}",
        find_prefix.text()
    );

    // 3. Case-insensitive Unicode search and UTF-8-safe offset slicing.
    let find_cafe = a
        .shim
        .call("read_screen", json!({"find": "café", "context": 0}));
    assert!(!find_cafe.is_error(), "{}", find_cafe.raw);
    assert!(
        find_cafe.text().contains("CAFÉ") && find_cafe.text().contains("café menu"),
        "expected case-insensitive Unicode match:\n{}",
        find_cafe.text()
    );

    let sliced = a
        .shim
        .call("read_screen", json!({"offset": 3, "max_chars": 500}));
    assert!(!sliced.is_error(), "{}", sliced.raw);
    assert!(
        sliced.text().contains("[showing chars 3.."),
        "expected offset footer on UTF-8 slice:\n{}",
        sliced.text()
    );
}
