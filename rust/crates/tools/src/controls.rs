//! `controls`: list interactive accessibility controls of the front window.

use ports::{BoxFuture, Control, Screen};
use serde_json::{Map, Value, json};

use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

pub struct Controls;

impl Tool for Controls {
    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "find": {
                    "type": "string",
                    "description": "Only list controls whose name or value contains this text (case-insensitive)."
                },
                "role": {
                    "type": "string",
                    "description": "Only list controls whose role contains this word (e.g. button, text, link, menu item)."
                }
            }
        });
        ToolSpec {
            name: "controls",
            description: "List interactive controls (buttons, fields, links, tabs, menu items) \
                          of the app in front via its accessibility tree, with numbered ids and \
                          center coordinates. Use `press_control` with an id or name to press or \
                          fill a control without guessing pixels. If the app publishes no \
                          accessibility tree, use `screenshot` instead."
                .into(),
            input_schema: schema.as_object().cloned().unwrap_or_default(),
        }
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
            let find = optional_string(&args, "find")?;
            let role = optional_string(&args, "role")?;
            Ok(match screen.controls(find, role).await {
                Ok(Some(list)) if list.is_empty() => {
                    ToolOutput::text("No matching accessibility controls found.")
                }
                Ok(Some(list)) => {
                    let lines: Vec<String> = list.iter().map(format_control).collect();
                    ToolOutput::text(lines.join("\n"))
                }
                Ok(None) => ToolOutput::text(
                    "The front app publishes no accessibility controls. Use `screenshot` instead.",
                ),
                Err(e) => ToolOutput::error(format!("Couldn't list controls: {e}")),
            })
        })
    }
}

fn optional_string(args: &Map<String, Value>, name: &str) -> Result<Option<String>, CallError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok((!s.trim().is_empty()).then(|| s.clone())),
        Some(other) => Err(CallError::InvalidArguments(format!(
            "`{name}` must be a string, not {other}"
        ))),
    }
}

fn format_control(c: &Control) -> String {
    let mut line = format!("{} {}", c.id, c.role);
    if !c.name.is_empty() {
        line.push_str(&format!(" {:?}", c.name));
    }
    if let Some(val) = &c.value {
        line.push_str(&format!(" = {:?}", val));
    }
    if let Some(at) = c.center {
        line.push_str(&format!(" @{},{}", at.x, at.y));
    }
    if !c.states.is_empty() {
        line.push_str(&format!(" [{}]", c.states.join(" ")));
    }
    line
}
