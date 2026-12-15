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
            let keys = args::string(&args, "keys")?;
            let repeat = args::count(&args, "repeat", 1, (1, 50))?;
            for i in 0..repeat {
                let res = if i + 1 < repeat {
                    screen.act_fast(Action::Key(keys.clone())).await
                } else {
                    screen.act(Action::Key(keys.clone())).await
                };
                if let Err(e) = res {
                    return Ok(ToolOutput::error(format!("Couldn't press {keys}: {e}")));
                }
            }
            Ok(ToolOutput::text(if repeat == 1 {
                format!("Pressed {keys}.")
            } else {
                format!("Pressed {keys} {repeat} times.")
            }))
        })
    }

    /// A key that may type a character may be one of a password, typed a
    /// key at a time: it is kept as one character. Known shortcuts are kept whole;
    /// unexpected fields or malformed values are redacted to their length.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        let mut logged = Map::new();
        for (key, value) in args {
            let safe = match key.as_str() {
                "keys" => match value.as_str() {
                    Some(combo) if may_type_a_character(combo) => json!({"characters": 1}),
                    Some(combo) if is_safe_combo_token(combo) => value.clone(),
                    _ => args::characters(value),
                },
                "repeat" if value.is_u64() => value.clone(),
                "screenshot" if value.is_boolean() => value.clone(),
                _ => args::characters(value),
            };
            logged.insert(key.clone(), safe);
        }
        logged
    }
}

/// Whether `combo` looks like a genuine key/shortcut token (short ASCII
/// keysym parts without whitespace), not an arbitrary secret pasted after `ctrl+`.
fn is_safe_combo_token(combo: &str) -> bool {
    !combo.is_empty()
        && combo.len() <= 40
        && !combo.chars().any(char::is_whitespace)
        && combo
            .split('+')
            .all(|part| part.is_empty() || (part.len() <= 16 && part.is_ascii()))
}

/// Whether pressing `combo` may type a character, as one key of a password
/// typed a key at a time would: a key that isn't a named non-character key
/// (`Return`, `F5`, `Left`), alone or with Shift (`z`, `shift+q`, `7`,
/// `exclam`, `KP_1`), and not a shortcut (`ctrl+l`, `alt+Left`).
fn may_type_a_character(combo: &str) -> bool {
    let (held, key) = match combo.strip_suffix("++") {
        Some(held) => (held, "+"),
        None if combo == "+" => ("", combo),
        None => combo.rsplit_once('+').unwrap_or(("", combo)),
    };
    let named = |name: &str, names: &[&str]| names.iter().any(|n| n.eq_ignore_ascii_case(name));
    let shortcut = held
        .split('+')
        .any(|modifier| named(modifier, SHORTCUT_MODIFIERS));
    let lower = key.to_ascii_lowercase();
    let function_key = lower
        .strip_prefix('f')
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    let no_character = named(key, NO_CHARACTER)
        || named(key, SHORTCUT_MODIFIERS)
        || function_key
        || lower.starts_with("xf86");
    !shortcut && !no_character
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
