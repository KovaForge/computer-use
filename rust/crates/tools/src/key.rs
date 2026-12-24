//! `key`: press a key or key combination on the agent's screen.

use ports::{Action, BoxFuture, Screen};
use serde_json::{Map, Value, json};

use crate::args;
use crate::registry::{CallError, Tool, ToolOutput, ToolSpec};

pub struct Key;

impl Tool for Key {
    fn name(&self) -> &'static str {
        "key"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "keys": {
                    "type": "string",
                    "description": "A key, or keys joined with +, held down in order and let go \
                                    of together: Return, Escape, Tab, BackSpace, Delete, Up, \
                                    Page_Down, F5, ctrl+l, ctrl+shift+t, alt+Left, super+Return.",
                },
                "repeat": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 50,
                    "default": 1,
                    "description": "How many times to press the key (1 to 50). Default 1.",
                },
                "hold_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 10000,
                    "default": 0,
                    "description": "How long to hold the key down before releasing, in \
                                    milliseconds (0 to 10000). Default 0 (instant tap).",
                },
                "screenshot": args::screenshot_schema(),
            },
            "required": ["keys"],
        });
        ToolSpec::new(
            "key",
            format!(
                "Press a key or key combination in the app on your screen. {}",
                args::INPUT_HINT
            ),
            schema,
        )
    }

    fn takes_screenshot(&self) -> bool {
        true
    }

    fn call<'a>(
        &'a self,
        screen: &'a dyn Screen,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            // FORK PATCH: #7: agents often send `key`; take it as `keys`.
            let name = if args.contains_key("keys") || !args.contains_key("key") {
                "keys"
            } else {
                "key"
            };
            let keys = args::string(&args, name)?;
            let repeat = args::count(&args, "repeat", 1, (1, 50))?;
            let hold_ms = args::count(&args, "hold_ms", 0, (0, 10_000))?;
            let action = || {
                if hold_ms > 0 {
                    Action::KeyHold {
                        combo: keys.clone(),
                        hold_ms,
                    }
                } else {
                    Action::Key(keys.clone())
                }
            };
            for i in 0..repeat {
                let res = if i + 1 < repeat {
                    screen.act_fast(action()).await
                } else {
                    screen.act(action()).await
                };
                if let Err(e) = res {
                    return Ok(ToolOutput::error(format!("Couldn't press {keys}: {e}")));
                }
            }
            Ok(ToolOutput::text(match (repeat, hold_ms) {
                (1, 0) => format!("Pressed {keys}."),
                (_, 0) => format!("Pressed {keys} {repeat} times."),
                (1, ms) => format!("Held {keys} for {ms}ms."),
                (_, ms) => format!("Held {keys} for {ms}ms ({repeat} times)."),
            }))
        })
    }

    /// A key that may type a character may be one of a password, typed a
    /// key at a time: it is kept as one character. Known shortcuts and
    /// non-character keys are kept whole; unknown multi-character tokens
    /// (even after `ctrl+`) and unexpected fields are redacted to their length.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        let mut logged = Map::new();
        for (key, value) in args {
            let safe = match key.as_str() {
                "keys" | "key" => match value.as_str() {
                    Some(combo) if is_safe_combo_token(combo) => value.clone(),
                    Some(combo) if may_type_a_character(combo) => json!({"characters": 1}),
                    _ => args::characters(value),
                },
                "repeat" if value.is_u64() => value.clone(),
                "hold_ms" if value.is_u64() => value.clone(),
                "screenshot" if value.is_boolean() => value.clone(),
                _ => args::characters(value),
            };
            logged.insert(key.clone(), safe);
        }
        logged
    }
}

/// Splits `combo` into `(held_modifiers, final_key)`, handling `+` and `ctrl++`.
fn split_combo(combo: &str) -> (&str, &str) {
    match combo.strip_suffix("++") {
        Some(held) => (held, "+"),
        None if combo == "+" => ("", combo),
        None => combo.rsplit_once('+').unwrap_or(("", combo)),
    }
}

fn named(name: &str, names: &[&str]) -> bool {
    names.iter().any(|n| n.eq_ignore_ascii_case(name))
}

fn is_modifier_token(token: &str) -> bool {
    named(token, SHORTCUT_MODIFIERS) || named(token, &["shift", "shift_l", "shift_r"])
}

fn is_function_key(key: &str) -> bool {
    let Some(rest) = key.strip_prefix(['f', 'F']) else {
        return false;
    };
    !rest.is_empty()
        && !rest.starts_with('0')
        && rest.bytes().all(|b| b.is_ascii_digit())
        && rest.parse::<u8>().is_ok_and(|n| (1..=24).contains(&n))
}

/// Genuine X11 `XF86<Letters>` keysym names (e.g. `XF86AudioRaiseVolume`),
/// never arbitrary digits, punctuation, or secrets like `xf86MySecret99`.
fn is_xf86_key(key: &str) -> bool {
    let Some(rest) = key.strip_prefix("XF86") else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 28
        && rest.starts_with(|c: char| c.is_ascii_uppercase())
        && rest.bytes().all(|b| b.is_ascii_alphabetic())
}

fn is_non_character_key(key: &str) -> bool {
    named(key, NO_CHARACTER)
        || named(key, SHORTCUT_MODIFIERS)
        || is_function_key(key)
        || is_xf86_key(key)
}

fn is_single_ascii_key(key: &str) -> bool {
    key.len() == 1 && key.bytes().all(|b| b.is_ascii_graphic())
}

/// Whether `combo` is a genuine shortcut or non-character key that is safe to
/// log in full without risking secret exfiltration.
fn is_safe_combo_token(combo: &str) -> bool {
    if combo.is_empty() || combo.len() > 40 || combo.chars().any(char::is_whitespace) {
        return false;
    }
    let (held, key) = split_combo(combo);
    if key.is_empty() || !key.is_ascii() {
        return false;
    }
    if held.is_empty() {
        return is_non_character_key(key);
    }
    if held.split('+').any(|m| !is_modifier_token(m)) {
        return false;
    }
    let has_shortcut = held
        .split('+')
        .any(|modifier| named(modifier, SHORTCUT_MODIFIERS));
    if has_shortcut {
        is_single_ascii_key(key) || is_non_character_key(key)
    } else {
        is_non_character_key(key)
    }
}

/// Whether pressing `combo` may type a character, as one key of a password
/// typed a key at a time would: a key that isn't a named non-character key
/// (`Return`, `F5`, `Left`), alone or with Shift (`z`, `shift+q`, `7`,
/// `exclam`, `KP_1`), and not a shortcut (`ctrl+l`, `alt+Left`).
fn may_type_a_character(combo: &str) -> bool {
    let (held, key) = split_combo(combo);
    let shortcut = held
        .split('+')
        .any(|modifier| named(modifier, SHORTCUT_MODIFIERS));
    !shortcut && !is_non_character_key(key)
}

/// Modifiers that make a key press a shortcut rather than typing.
const SHORTCUT_MODIFIERS: &[&str] = &[
    "ctrl",
    "control",
    "control_l",
    "control_r",
    "alt",
    "alt_l",
    "alt_r",
    "super",
    "super_l",
    "super_r",
    "meta",
    "meta_l",
    "meta_r",
    "win",
    "cmd",
    "hyper_l",
    "hyper_r",
];

/// Keys that type no character (besides F1, F2 and so on, and XF86 keys).
const NO_CHARACTER: &[&str] = &[
    "return",
    "enter",
    "kp_enter",
    "tab",
    "iso_left_tab",
    "escape",
    "esc",
    "backspace",
    "delete",
    "del",
    "insert",
    "home",
    "end",
    "up",
    "down",
    "left",
    "right",
    "page_up",
    "page_down",
    "prior",
    "next",
    "pageup",
    "pgup",
    "pagedown",
    "pgdn",
    "print",
    "pause",
    "scroll_lock",
    "caps_lock",
    "num_lock",
    "menu",
    "shift",
    "shift_l",
    "shift_r",
];
