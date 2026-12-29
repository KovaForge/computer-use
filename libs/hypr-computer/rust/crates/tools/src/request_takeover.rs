//! `request_takeover`: ask the user to take over the agent's screen (for
//! sign-in, 2FA, CAPTCHA, or other manual steps) and wait until they hand
//! control back, decline, stop, or time out.

use std::time::Duration;

use ports::{BoxFuture, Screen, TakeOverOutcome};
use serde_json::{Map, Value, json};

use crate::args;
use crate::registry::{CallError, Effect, Guard, Tool, ToolOutput, ToolSpec};

pub struct RequestTakeOver;

const MAX_REASON: usize = 200;
const MIN_TIMEOUT_S: u32 = 30;
const MAX_TIMEOUT_S: u32 = 600;
const DEFAULT_TIMEOUT_S: u32 = 300;

/// Validates and sanitizes `reason` into a single line of 1..=200 characters
/// with all control characters stripped.
fn parse_reason(args: &Map<String, Value>) -> Result<String, CallError> {
    let raw = match args.get("reason") {
        Some(Value::String(s)) => s.as_str(),
        Some(other) => {
            return Err(args::invalid(format!(
                "`reason` must be a non-empty string, not {other}"
            )));
        }
        None => return Err(args::invalid("`reason` is required")),
    };
    let filtered: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let clean = filtered.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = clean.chars().count();
    if count == 0 {
        return Err(args::invalid(
            "`reason` must be a non-empty single-line string (1 to 200 characters)",
        ));
    }
    if count > MAX_REASON {
        return Err(args::invalid(format!(
            "`reason` must be at most {MAX_REASON} characters, not {count}"
        )));
    }
    Ok(clean)
}

impl Tool for RequestTakeOver {
    fn name(&self) -> &'static str {
        "request_takeover"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "request_takeover",
            "Ask the user to take over your screen for a manual step (such as login, 2FA, \
             CAPTCHA, or password entry) and wait until they hand control back (`Escape` twice \
             or `hypr-computer give`), decline, stop, or time out. Sends a desktop notification \
             with Take over and Cancel actions. Ends with a fresh screenshot by default; pass \
             `screenshot: false` to omit it.",
            json!({
                "type": "object",
                "properties": {
                    "reason": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_REASON,
                        "description": "Short single-line reason shown to the user (1 to 200 \
                                        characters), e.g. \"Enter 2FA code\" or \"Solve CAPTCHA\"."
                    },
                    "timeout_s": {
                        "type": "integer",
                        "minimum": MIN_TIMEOUT_S,
                        "maximum": MAX_TIMEOUT_S,
                        "default": DEFAULT_TIMEOUT_S,
                        "description": "Seconds to wait for the user to take over before timing \
                                        out (30 to 600, default 300)."
                    },
                    "screenshot": args::screenshot_on_schema(),
                },
                "required": ["reason"],
            }),
        )
    }

    fn effect(&self) -> Effect {
        Effect::Input
    }

    fn takes_screenshot(&self) -> bool {
        true
    }

    fn screenshot_by_default(&self) -> bool {
        true
    }

    fn call_guarded<'a>(
        &'a self,
        _screen: &'a dyn Screen,
        guard: &'a Guard<'a>,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            let reason = parse_reason(&args)?;
            let timeout_s = args::count(
                &args,
                "timeout_s",
                DEFAULT_TIMEOUT_S,
                (MIN_TIMEOUT_S, MAX_TIMEOUT_S),
            )?;
            let timeout = Duration::from_secs(u64::from(timeout_s));
            Ok(
                match guard.session().request_takeover(reason, timeout).await {
                    Ok(TakeOverOutcome::HandedBack) => {
                        ToolOutput::text("The user took over your screen and handed control back.")
                    }
                    Ok(TakeOverOutcome::Declined) => ToolOutput::error("User declined takeover."),
                    Ok(TakeOverOutcome::TimedOut) => ToolOutput::error(format!(
                        "Takeover request timed out after {timeout_s}s without user response."
                    )),
                    Ok(TakeOverOutcome::Stopped) => ToolOutput::error("Stopped by the user."),
                    Err(why) => ToolOutput::error(why),
                },
            )
        })
    }
}
