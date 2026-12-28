//! `read_clipboard`: read UTF-8 text from the agent's isolated screen clipboard.

use ports::{BoxFuture, Screen};
use serde_json::{Map, Value, json};

use crate::args;
use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

const DEFAULT_MAX_CHARS: u32 = 16_000;
const MIN_MAX_CHARS: u32 = 1;
const MAX_MAX_CHARS: u32 = 64_000;

pub struct ReadClipboard;

impl Tool for ReadClipboard {
    fn name(&self) -> &'static str {
        "read_clipboard"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "max_chars": {
                    "type": "integer",
                    "minimum": MIN_MAX_CHARS,
                    "maximum": MAX_MAX_CHARS,
                    "default": DEFAULT_MAX_CHARS,
                    "description": "Maximum number of characters to return (1 to 64000, default 16000).",
                },
            },
        });
        ToolSpec::new(
            "read_clipboard",
            "Read plain UTF-8 text from your isolated screen clipboard (never the user's \
             desktop clipboard). Useful for reading text copied from terminals or apps \
             without accessibility trees.",
            schema,
        )
    }

    fn effect(&self) -> Effect {
        Effect::Look
    }

    fn call<'a>(
        &'a self,
        screen: &'a dyn Screen,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            let max_chars = args::count(
                &args,
                "max_chars",
                DEFAULT_MAX_CHARS,
                (MIN_MAX_CHARS, MAX_MAX_CHARS),
            )? as usize;
            Ok(match screen.read_clipboard().await {
                Ok(Some(text)) if !text.is_empty() => match text.char_indices().nth(max_chars) {
                    Some((byte_idx, _)) => {
                        let total = text.chars().count();
                        let clipped = &text[..byte_idx];
                        ToolOutput::text(format!(
                            "{clipped}\n\n[truncated at {max_chars} of {total} characters]"
                        ))
                    }
                    None => ToolOutput::text(text),
                },
                Ok(_) => {
                    ToolOutput::text("The screen clipboard is empty (or holds no plain text).")
                }
                Err(e) => ToolOutput::error(format!("Couldn't read clipboard: {e}")),
            })
        })
    }
}
