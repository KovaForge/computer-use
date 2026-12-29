//! `controls`: list interactive accessibility controls of the front window.

use ports::{BoxFuture, Control, Screen};
use serde_json::{Map, Value, json};

use crate::args;
use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

pub struct Controls;

const DEFAULT_LIMIT: u32 = 150;

impl Tool for Controls {
    fn name(&self) -> &'static str {
        "controls"
    }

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
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 500,
                    "default": DEFAULT_LIMIT,
                    "description": "Maximum controls to return (default 150)."
                }
            }
        });
        ToolSpec::new(
            "controls",
            "List interactive controls (buttons, fields, links, tabs, menu items) of the \
             app or web page in front, with numbered ids and center coordinates. Use \
             `press_control` with an id or name to press or fill without guessing pixels. \
             If the app publishes no accessibility tree, use `screenshot` instead.",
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
            let find = args::optional_string(&args, "find")?;
            let role = args::optional_string(&args, "role")?;
            let limit = args::count(&args, "limit", DEFAULT_LIMIT, (1, 500))? as usize;
            Ok(match screen.controls_limited(find, role, limit).await {
                Ok(Some(list)) if list.is_empty() => {
                    ToolOutput::text("No matching accessibility controls found.")
                }
                Ok(Some(list)) => {
                    let total = list.len();
                    let mut lines: Vec<String> =
                        list.iter().take(limit).map(format_control).collect();
                    if total > limit {
                        lines.push(format!(
                            "… ({} more controls; filter with `find` or `role`)",
                            total - limit
                        ));
                    }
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
