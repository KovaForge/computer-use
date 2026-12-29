//! `type`: type or paste text into the app on the agent's screen.

use ports::{Action, BoxFuture, Screen};
use serde_json::{Map, Value, json};

use crate::args;
use crate::registry::{CallError, Tool, ToolOutput, ToolSpec};

/// Maximum UTF-8 byte length accepted when `paste: true` (64 KiB).
const MAX_PASTE_BYTES: usize = 64 * 1024;

/// Terminal emulators where clipboard paste uses `ctrl+shift+v` instead of `ctrl+v`.
const TERMINAL_APPS: &[&str] = &[
    "foot",
    "footclient",
    "alacritty",
    "kitty",
    "wezterm",
    "wezterm-gui",
    "ghostty",
    "konsole",
    "xterm",
    "uxterm",
    "urxvt",
    "rxvt",
    "st",
    "gnome-terminal",
    "gnome-terminal-server",
    "xfce4-terminal",
    "mate-terminal",
    "lxterminal",
    "qterminal",
    "tilix",
    "terminator",
    "sakura",
    "rio",
    "contour",
    "blackbox",
    "ptyxis",
    "kgx",
    "yakuake",
    "guake",
    "tilda",
];

pub struct Type;

impl Tool for Type {
    fn name(&self) -> &'static str {
        "type"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "What to type (or paste when `paste: true`). \\n presses Enter, \\t Tab.",
                },
                "paste": {
                    "type": "boolean",
                    "default": false,
                    "description": "Paste via your isolated screen clipboard instead of typing key by key \
                                    (up to 64 KB; default false). Ideal for multi-line code or JSON where \
                                    auto-indent would mangle keystrokes; automatically sends ctrl+shift+v in \
                                    terminals and ctrl+v elsewhere. Never touches the user's desktop clipboard.",
                },
                "screenshot": args::screenshot_schema(),
            },
            "required": ["text"],
        });
        ToolSpec::new(
            "type",
            format!(
                "Type text into the app on your screen, as key presses, in order, or pass \
                 `paste: true` to paste via your isolated screen clipboard in one call \
                 (ideal for multi-line code/JSON). {}",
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
            let text = args::string(&args, "text")?;
            let paste = args::flag(&args, "paste")?;
            let chars = text.chars().count();
            if paste {
                if text.len() > MAX_PASTE_BYTES {
                    return Err(args::invalid(format!(
                        "`text` is {} bytes; at most {MAX_PASTE_BYTES} bytes are allowed when `paste` is true",
                        text.len()
                    )));
                }
                let front = screen.front_app().await;
                let shortcut = paste_shortcut(front.as_deref());
                if let Err(e) = screen.set_clipboard(&text).await {
                    return Ok(ToolOutput::error(format!("Couldn't set clipboard: {e}")));
                }
                return Ok(match screen.act(Action::Key(shortcut.to_owned())).await {
                    Ok(()) => ToolOutput::text(format!("Pasted {chars} characters ({shortcut}).")),
                    Err(e) => ToolOutput::error(format!("Couldn't paste ({shortcut}): {e}")),
                });
            }
            args::check_typable(&text)?;
            Ok(match screen.act(Action::Type(text)).await {
                Ok(()) => ToolOutput::text(format!("Typed {chars} characters.")),
                Err(e) => ToolOutput::error(format!("Couldn't type: {e}")),
            })
        })
    }

    /// What was typed or pasted may be a password: only its length is kept, of
    /// every argument, so a misnamed `text` is kept no better; only boolean
    /// `screenshot` and `paste` flags are kept verbatim, as they hold no secret.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        args.iter()
            .map(|(name, value)| {
                let kept = match value {
                    Value::Bool(_) if matches!(name.as_str(), "screenshot" | "paste") => {
                        value.clone()
                    }
                    _ => args::characters(value),
                };
                (name.clone(), kept)
            })
            .collect()
    }
}

fn is_terminal_app(app: Option<&str>) -> bool {
    let Some(app) = app else {
        return false;
    };
    let name = app.rsplit('/').next().unwrap_or(app);
    TERMINAL_APPS
        .iter()
        .any(|term| term.eq_ignore_ascii_case(name))
}

fn paste_shortcut(front_app: Option<&str>) -> &'static str {
    if is_terminal_app(front_app) {
        "ctrl+shift+v"
    } else {
        "ctrl+v"
    }
}
