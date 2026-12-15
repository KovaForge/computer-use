//! `read_screen`: read visible text of the front window via accessibility.

use ports::{BoxFuture, Screen};
use serde_json::{Map, Value, json};

use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

pub struct ReadScreen;

impl Tool for ReadScreen {
    fn name(&self) -> &'static str {
        "read_screen"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "read_screen",
            "Read the visible text of the app or web page in front via its accessibility \
             tree (without taking a screenshot). Skips password fields. If the app publishes \
             no accessibility text, use `screenshot` instead.",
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
            Ok(match screen.read_text().await {
                Ok(Some(text)) => ToolOutput::text(text),
                Ok(None) => ToolOutput::text(
                    "The front app publishes no accessibility text. Use `screenshot` instead.",
                ),
                Err(e) => ToolOutput::error(format!("Couldn't read screen text: {e}")),
            })
        })
    }
}
