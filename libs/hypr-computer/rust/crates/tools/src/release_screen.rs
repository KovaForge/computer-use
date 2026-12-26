//! `release_screen`: release this session's live-view slot on the user's
//! desktop so another waiting agent can be shown, while keeping the session
//! alive.

use ports::{BoxFuture, Screen};
use serde_json::{Map, Value, json};

use crate::registry::{CallError, Effect, Guard, Tool, ToolOutput, ToolSpec};

pub struct ReleaseScreen;

fn released() -> ToolOutput {
    ToolOutput::text(
        "Released live-view slot. Your session stays alive and will re-acquire a slot \
         automatically on your next screen tool call.",
    )
}

impl Tool for ReleaseScreen {
    fn name(&self) -> &'static str {
        "release_screen"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "release_screen",
            "Release your Workspace 10 live-view slot when you finish a task (unless the user \
             asked to keep the window open), so another waiting agent can be shown. Your session \
             stays alive and will silently re-acquire a slot if you use the screen again. Safe to \
             call more than once.",
            json!({"type": "object", "properties": {}}),
        )
    }

    fn effect(&self) -> Effect {
        Effect::Look
    }

    fn needs_view(&self) -> bool {
        false
    }

    fn without_session(&self) -> Option<ToolOutput> {
        Some(released())
    }

    fn call_guarded<'a>(
        &'a self,
        _screen: &'a dyn Screen,
        guard: &'a Guard<'a>,
        _args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            Ok(match guard.session().release_screen().await {
                Ok(()) => released(),
                Err(why) => ToolOutput::error(format!("Couldn't release live-view slot: {why}")),
            })
        })
    }
}
