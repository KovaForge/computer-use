//! `windows`: list open top-level windows on the agent's screen.

use ports::{BoxFuture, Screen, WindowInfo};
use serde_json::{Map, Value, json};

use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

pub struct Windows;

impl Tool for Windows {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "windows",
            "List open windows on your screen with their stable numeric `id`, app name, \
             title, and which one is currently in `(front)`. Use `focus_window` to switch \
             between open windows without closing or relaunching apps.",
            json!({"type": "object", "properties": {}}),
        )
    }

    fn effect(&self) -> Effect {
        Effect::Look
    }

    fn call<'a>(
        &'a self,
        screen: &'a dyn Screen,
        _args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            Ok(match screen.windows().await {
                Ok(list) if list.is_empty() => ToolOutput::text("No open windows."),
                Ok(list) => {
                    let lines: Vec<String> = list.iter().map(format_window).collect();
                    ToolOutput::text(lines.join("\n"))
                }
                Err(e) => ToolOutput::error(format!("Couldn't list windows: {e}")),
            })
        })
    }
}

pub(crate) fn display_app(w: &WindowInfo) -> &str {
    if !w.app_id.is_empty() {
        w.app_id.as_str()
    } else {
        w.app.as_deref().unwrap_or("unknown")
    }
}

pub(crate) fn format_window(w: &WindowInfo) -> String {
    let mut line = format!("[{}] {} {:?}", w.id, display_app(w), w.title);
    if w.front {
        line.push_str(" (front)");
    }
    line
}
