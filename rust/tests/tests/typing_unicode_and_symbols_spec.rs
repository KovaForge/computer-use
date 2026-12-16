//! Regression specs for GitHub Issue #230 and standalone uppercase `key("A")`:
//! 1. All 95 printable ASCII characters (especially `$`) in both `foot` and Chromium.
//! 2. Multi-character BMP Unicode (`éàüñçß€£¥§°±×÷日本語한국어`) in both `foot` and Chromium.
//! 3. SMP emoji (`🚀🎉`, ZWJ sequences, mixed ASCII+BMP+SMP+newlines) in both `foot` and Chromium.
//! 4. Standalone `key("A")` shifts to `'A'` (matching `key("!")` and `key("$")`), while
//!    multi-key chords like `key("CTRL+L")` remain unshifted `ctrl+l`.
#![forbid(unsafe_code)]
#![allow(clippy::duplicate_mod)]

#[path = "../spec25/mod.rs"]
mod spec25;
#[path = "../spec26/mod.rs"]
mod spec26;

use serde_json::json;
use spec25::probe::{Event, Mods, all_keys_released, keysym, non_modifier_presses};
use spec26::web::Page;

const ALL_PRINTABLE_ASCII: &str = r##" !"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\]^_`abcdefghijklmnopqrstuvwxyz{|}~"##;
const BMP_UNICODE: &str = "éàüñçß€£¥§°±×÷日本語한국어";
const SMP_EMOJI: &str = "🚀🎉";
const MIXED_COMPLEX: &str = "Price: $42.50 €10 — café 🚀🎉 👨‍👩‍👧‍👦";

const NONE: Mods = Mods {
    ctrl: false,
    shift: false,
    alt: false,
    logo: false,
};

fn input_page() -> Page {
    Page::html(
        r#"<!doctype html>
<html><head><meta charset="utf-8"><title>Typing Test</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <label for="box">Input Box</label>
  <input id="box" aria-label="Input Box" type="text" value="" style="width:900px;font-size:18px" />
  <label for="area">Multiline Box</label>
  <textarea id="area" aria-label="Multiline Box" rows="4" cols="60"></textarea>
  <button id="dump-box" onclick="document.getElementById('out').textContent = 'VALUE:' + JSON.stringify(document.getElementById('box').value)">Dump Box</button>
  <button id="dump-area" onclick="document.getElementById('out').textContent = 'VALUE:' + JSON.stringify(document.getElementById('area').value)">Dump Area</button>
  <pre id="out">EMPTY</pre>
</body></html>"#,
    )
}

fn read_dumped_value(a: &mut spec26::Agent, button: &str) -> String {
    let pressed = a.shim.call("press_control", json!({"name": button}));
    assert!(
        !pressed.is_error(),
        "press_control {button} failed: {}",
        pressed.raw
    );
    let read = a.shim.call("read_screen", json!({}));
    assert!(!read.is_error(), "read_screen failed: {}", read.raw);
    let text = read.text();
    let json_str = text
        .lines()
        .find_map(|line| line.split_once("VALUE:").map(|(_, v)| v.trim()))
        .unwrap_or_else(|| panic!("no VALUE: marker in read_screen output:\n{text}"));
    serde_json::from_str(json_str)
        .unwrap_or_else(|e| panic!("failed to parse JSON string {json_str:?}: {e}"))
}

#[test]
fn foot_receives_all_ascii_bmp_unicode_and_smp_emoji() {
    let env = spec25::Env::new();
    let _daemon = spec25::Daemon::start(&env);
    let mut shim = spec25::Shim::ready(&env);
    let out = env.path("typed.txt");
    if spec25::launch_foot(&mut shim, &format!("cat > '{}'", out.display())).is_none() {
        return;
    }

    let expected = format!("{ALL_PRINTABLE_ASCII}\n{BMP_UNICODE}\n{SMP_EMOJI}\n{MIXED_COMPLEX}\n");
    shim.ok(
        "type",
        json!({ "text": format!("{ALL_PRINTABLE_ASCII}\n") }),
    );
    shim.ok("type", json!({ "text": format!("{BMP_UNICODE}\n") }));
    shim.ok("type", json!({ "text": format!("{SMP_EMOJI}\n") }));
    shim.ok("type", json!({ "text": format!("{MIXED_COMPLEX}\n") }));

    assert_eq!(spec25::wait_for_file(&out, &expected), expected);
}

#[test]
fn chromium_receives_all_ascii_bmp_unicode_smp_emoji_and_keys() {
    let mut a = spec26::Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/typing", input_page());
    a.shim.open(&a.web.url("/typing"));

    // 1. All 95 printable ASCII characters (including `$`).
    let focus = a.shim.call("press_control", json!({"name": "Input Box"}));
    assert!(!focus.is_error(), "focus failed: {}", focus.raw);
    a.shim.ok("type", json!({"text": ALL_PRINTABLE_ASCII}));
    assert_eq!(
        read_dumped_value(&mut a, "Dump Box"),
        ALL_PRINTABLE_ASCII,
        "Chromium dropped or corrupted printable ASCII"
    );

    // 2. Multi-character BMP Unicode (all 20 distinct chars, including `€`, `±`, CJK, Hangul).
    let fill_bmp = a.shim.call(
        "press_control",
        json!({"name": "Input Box", "text": BMP_UNICODE}),
    );
    assert!(
        !fill_bmp.is_error(),
        "press_control BMP failed: {}",
        fill_bmp.raw
    );
    assert_eq!(
        read_dumped_value(&mut a, "Dump Box"),
        BMP_UNICODE,
        "Chromium dropped or corrupted BMP Unicode"
    );

    // 3. SMP emoji (`🚀🎉`) and mixed ASCII + BMP + ZWJ emoji.
    let fill_smp = a.shim.call(
        "press_control",
        json!({"name": "Input Box", "text": SMP_EMOJI}),
    );
    assert!(
        !fill_smp.is_error(),
        "press_control SMP failed: {}",
        fill_smp.raw
    );
    assert_eq!(
        read_dumped_value(&mut a, "Dump Box"),
        SMP_EMOJI,
        "Chromium dropped or corrupted SMP emoji"
    );

    let fill_mixed = a.shim.call(
        "press_control",
        json!({"name": "Input Box", "text": MIXED_COMPLEX}),
    );
    assert!(
        !fill_mixed.is_error(),
        "press_control mixed failed: {}",
        fill_mixed.raw
    );
    assert_eq!(
        read_dumped_value(&mut a, "Dump Box"),
        MIXED_COMPLEX,
        "Chromium dropped or corrupted mixed ASCII+BMP+SMP text"
    );

    // 4. Multiline text with SMP emoji and real Enter newline in `<textarea>`.
    let multiline = "First $10 🚀\nSecond €20 🎉";
    let fill_area = a.shim.call(
        "press_control",
        json!({"name": "Multiline Box", "text": multiline}),
    );
    assert!(
        !fill_area.is_error(),
        "press_control textarea failed: {}",
        fill_area.raw
    );
    assert_eq!(
        read_dumped_value(&mut a, "Dump Area"),
        multiline,
        "Chromium misordered or dropped multiline SMP text"
    );

    // 5. Individual `key` calls including standalone uppercase `A`, `$`, and `€`.
    let clear = a
        .shim
        .call("press_control", json!({"name": "Input Box", "text": ""}));
    assert!(!clear.is_error(), "clear failed: {}", clear.raw);
    for k in ["A", "a", "!", "$", "€"] {
        a.shim.ok("key", json!({"keys": k}));
    }
    assert_eq!(
        read_dumped_value(&mut a, "Dump Box"),
        "Aa!$€",
        "standalone key presses did not preserve case or symbols in Chromium"
    );
}

fn press_probe(a: &mut spec25::Agent, keys: &str) -> Vec<Event> {
    a.probe.wait_keyboard_focus();
    let mark = a.probe.mark();
    a.shim.ok("key", json!({ "keys": keys }));
    a.probe.wait_for(mark, |e| {
        e.iter()
            .any(|e| matches!(e, Event::Key { pressed: false, .. }))
            && all_keys_released(e)
    });
    a.probe.settle(mark)
}

#[test]
fn standalone_uppercase_key_shifts_while_chords_stay_unshifted() {
    let mut a = spec25::Agent::with_probe();

    let shift = Mods {
        shift: true,
        ..NONE
    };
    let ctrl = Mods { ctrl: true, ..NONE };

    for (combo, expected_sym, expected_mods) in [
        ("A", "A", shift),
        ("a", "a", NONE),
        ("!", "exclam", shift),
        ("$", "dollar", shift),
        ("CTRL+L", "l", ctrl),
    ] {
        let events = press_probe(&mut a, combo);
        let presses = non_modifier_presses(&events);
        assert!(
            matches!(
                presses.as_slice(),
                [(sym, _, mods)] if *sym == keysym(expected_sym) && *mods == expected_mods
            ),
            "{combo} expected ({expected_sym}, {expected_mods:?}), got {presses:?} (all: {events:?})"
        );
        assert!(
            all_keys_released(&events),
            "{combo} left a key down: {events:?}"
        );
    }
}
