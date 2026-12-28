//! `press_control`: press or fill an accessibility control by id or name.

use ports::{BoxFuture, ControlTarget, Screen};
use serde_json::{Map, Value, json};

use crate::args::{self, invalid};
use crate::recording;
use crate::registry::{CallError, Guard, Tool, ToolOutput, ToolSpec};

pub struct PressControl;

impl Tool for PressControl {
    fn name(&self) -> &'static str {
        "press_control"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based control number from the latest `controls` listing."
                },
                "name": {
                    "type": "string",
                    "description": "Control name to match (case-insensitive) when you don't pass `id`."
                },
                "text": {
                    "type": "string",
                    "description": "Fill an editable field with this text (\"\" clears it). Refused on password fields."
                },
                "enter": {
                    "type": "boolean",
                    "default": false,
                    "description": "Press Return after filling `text`. Default false."
                },
                "screenshot": args::screenshot_schema(),
            }
        });
        ToolSpec::new(
            "press_control",
            format!(
                "Press a button, tab, link, checkbox or menu item — or fill an editable \
                 field — by `id` (from `controls`) or by `name`, on native apps and web \
                 pages. Pass `text` to fill a field (`enter: true` also presses Return). {}",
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
            let (output, _) = execute(screen, args).await?;
            Ok(output)
        })
    }

    fn call_guarded<'a>(
        &'a self,
        screen: &'a dyn Screen,
        guard: &'a Guard<'a>,
        mut args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            args::flag(&args, "screenshot")?;
            let original = args.clone();
            args.remove("screenshot");
            let (output, canonical_name) = execute(screen, args).await?;
            if !output.is_error
                && let Some(name) = canonical_name
                && let Some(rewritten) = recording::canonicalize_press_control(&original, &name)
            {
                guard.set_recorded_args(rewritten);
            }
            Ok(output)
        })
    }

    /// Keep only non-secret known arguments; redact `text` and any unknown key
    /// so a misspelled key can never leak sensitive input to the action log.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        args.iter()
            .map(|(name, value)| {
                let kept = match name.as_str() {
                    "id" | "name" => value.clone(),
                    "enter" | "screenshot" if value.is_boolean() => value.clone(),
                    _ => args::characters(value),
                };
                (name.clone(), kept)
            })
            .collect()
    }
}

async fn execute(
    screen: &dyn Screen,
    args: Map<String, Value>,
) -> Result<(ToolOutput, Option<String>), CallError> {
    let id = match args.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n >= 1)
                .ok_or_else(|| invalid(format!("`id` must be a whole number >= 1, not {v}")))?,
        ),
    };
    let name = match args.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(other) => {
            return Err(invalid(format!(
                "`name` must be a non-empty string, not {other}"
            )));
        }
    };
    let target = match (id, name) {
        (Some(id), _) => ControlTarget::Id(id),
        (None, Some(name)) => ControlTarget::Name(name),
        (None, None) => {
            return Ok((
                ToolOutput::error("Pass `id` (from `controls`) or `name` to pick a control."),
                None,
            ));
        }
    };
    let text = match args.get("text") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            args::check_typable(s)?;
            Some(s.clone())
        }
        Some(other) => {
            return Err(invalid(format!("`text` must be a string, not {other}")));
        }
    };
    let enter = args::flag(&args, "enter")?;
    Ok(match screen.press_control(target, text, enter).await {
        Ok(done) => (ToolOutput::text(done.summary), done.canonical_name),
        Err(e) => (
            ToolOutput::error(format!("Couldn't press control: {e}")),
            None,
        ),
    })
}
