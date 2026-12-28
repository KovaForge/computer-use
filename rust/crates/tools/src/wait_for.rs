//! `wait_for`: wait until a UI, URL, or screen condition holds or times out.

use ports::{BoxFuture, Screen, WaitCondition};
use serde_json::{Map, Value, json};

use crate::args::{self, invalid};
use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

pub struct WaitFor;

const MIN_TIMEOUT_MS: u32 = 500;
const MAX_TIMEOUT_MS: u32 = 30_000;
const DEFAULT_TIMEOUT_MS: u32 = 5_000;
const TIMED_OUT_PREFIX: &str = "Timed out ";

fn optional_non_empty(args: &Map<String, Value>, name: &str) -> Result<Option<String>, CallError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.clone())),
        Some(other) => Err(invalid(format!(
            "`{name}` must be a non-empty string, not {other}"
        ))),
    }
}

/// Parses and validates `wait_for` arguments into a [`WaitCondition`].
pub(crate) fn parse_condition(args: &Map<String, Value>) -> Result<WaitCondition, CallError> {
    let condition = WaitCondition {
        text: optional_non_empty(args, "text")?,
        text_gone: optional_non_empty(args, "text_gone")?,
        control: optional_non_empty(args, "control")?,
        control_gone: optional_non_empty(args, "control_gone")?,
        url_contains: optional_non_empty(args, "url_contains")?,
        screen_change: args::flag(args, "screen_change")?,
        timeout_ms: args::count(
            args,
            "timeout_ms",
            DEFAULT_TIMEOUT_MS,
            (MIN_TIMEOUT_MS, MAX_TIMEOUT_MS),
        )?,
    };
    if !condition.has_condition() {
        return Err(invalid(
            "at least one condition is required: `text`, `text_gone`, `control`, \
             `control_gone`, `url_contains`, or `screen_change: true`",
        ));
    }
    Ok(condition)
}

/// Whether `text` is a timeout summary returned by [`WaitFor`].
pub(crate) fn timed_out(text: &str) -> bool {
    text.starts_with(TIMED_OUT_PREFIX)
}

impl Tool for WaitFor {
    fn name(&self) -> &'static str {
        "wait_for"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "Wait until visible accessibility text contains this text (case-insensitive). Skips password fields.",
                },
                "text_gone": {
                    "type": "string",
                    "description": "Wait until visible accessibility text no longer contains this text (case-insensitive).",
                },
                "control": {
                    "type": "string",
                    "description": "Wait until an interactive accessibility control matches this name or value (case-insensitive). Skips password values.",
                },
                "control_gone": {
                    "type": "string",
                    "description": "Wait until no interactive accessibility control matches this name or value (case-insensitive).",
                },
                "url_contains": {
                    "type": "string",
                    "description": "Wait until the active browser tab's URL contains this substring (case-insensitive).",
                },
                "screen_change": {
                    "type": "boolean",
                    "default": false,
                    "description": "Wait until the screen draws a new frame or the front window changes. Default false.",
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": MIN_TIMEOUT_MS,
                    "maximum": MAX_TIMEOUT_MS,
                    "default": DEFAULT_TIMEOUT_MS,
                    "description": "Maximum time to wait in milliseconds (500 to 30000). Default 5000.",
                },
                "screenshot": args::screenshot_schema(),
            },
        });
        ToolSpec::new(
            "wait_for",
            "Wait until a condition holds on your screen (text or control appears/disappears, \
             browser URL contains a substring, or the screen changes) or until `timeout_ms` \
             elapses (default 5000ms, max 30000ms). Pass at least one condition; when several \
             are passed, all must hold. Pass `screenshot: true` to include a screenshot after, \
             or use as a step inside `batch`.",
            schema,
        )
    }

    fn effect(&self) -> Effect {
        Effect::Look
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
            let condition = parse_condition(&args)?;
            Ok(match screen.wait_for(condition).await {
                Ok(outcome) if outcome.matched => ToolOutput::text(format!(
                    "Matched {} after {}ms.",
                    outcome.detail, outcome.elapsed_ms
                )),
                Ok(outcome) => ToolOutput::text(format!(
                    "{TIMED_OUT_PREFIX}after {}ms waiting for {}.",
                    outcome.elapsed_ms, outcome.detail
                )),
                Err(e) => ToolOutput::error(format!("Couldn't wait: {e}")),
            })
        })
    }
}
