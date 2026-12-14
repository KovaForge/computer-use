//! `press_control`: press or fill an accessibility control by id or name.

use ports::{BoxFuture, ControlTarget, Screen};
use serde_json::{Map, Value, json};

use crate::args;
use crate::registry::{CallError, Tool, ToolOutput, ToolSpec};

pub struct PressControl;

impl Tool for PressControl {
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
        ToolSpec {
            name: "press_control",
            description: "Press a button, tab, link, checkbox or menu item — or fill an editable \
                          field — by `id` (from `controls`) or by `name`, using accessibility \
                          actions with a click fallback. Pass `text` to fill a field (`enter: \
                          true` also presses Return). With `screenshot: true`, ends with a \
                          screenshot of your screen."
                .into(),
            input_schema: schema.as_object().cloned().unwrap_or_default(),
        }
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
            let id = match args.get("id") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .filter(|n| *n >= 1)
                        .ok_or_else(|| {
                            CallError::InvalidArguments(format!(
                                "`id` must be a whole number >= 1, not {v}"
                            ))
                        })?,
                ),
            };
            let name = match args.get("name") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
                Some(other) => {
                    return Err(CallError::InvalidArguments(format!(
                        "`name` must be a non-empty string, not {other}"
                    )));
                }
            };
            let target = match (id, name) {
                (Some(id), _) => ControlTarget::Id(id),
                (None, Some(name)) => ControlTarget::Name(name),
                (None, None) => {
                    return Ok(ToolOutput::error(
                        "Pass `id` (from `controls`) or `name` to pick a control.",
                    ));
                }
            };
            let text = match args.get("text") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => {
                    if let Some(c) = s
                        .chars()
                        .find(|c| c.is_control() && !matches!(c, '\n' | '\t'))
                    {
                        return Err(CallError::InvalidArguments(format!(
                            "`text` has the control character {c:?}; only \\n and \\t are allowed"
                        )));
                    }
                    Some(s.clone())
                }
                Some(other) => {
                    return Err(CallError::InvalidArguments(format!(
                        "`text` must be a string, not {other}"
                    )));
                }
            };
            let enter = args::flag(&args, "enter")?;
            Ok(match screen.press_control(target, text, enter).await {
                Ok(done) => ToolOutput::text(done.summary),
                Err(e) => ToolOutput::error(format!("Couldn't press control: {e}")),
            })
        })
    }

    /// `text` may hold sensitive input: keep only its character count in the
    /// action log, just as `type` does.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        args.iter()
            .map(|(name, value)| {
                let kept = if name == "text" {
                    args::characters(value)
                } else {
                    value.clone()
                };
                (name.clone(), kept)
            })
            .collect()
    }
}
