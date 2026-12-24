//! FORK PATCH: #3: `mouse_down`: move to a point and press a pointer button
//! without releasing it, so the agent can inspect mid-drag state or press keys
//! before calling `mouse_up`.

use ports::{Action, BoxFuture, Button, Screen};
use serde_json::{Map, Value, json};

use crate::args;
use crate::registry::{CallError, Tool, ToolOutput, ToolSpec};

pub struct MouseDown;

impl Tool for MouseDown {
    fn name(&self) -> &'static str {
        "mouse_down"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "x": {"type": "integer", "description": "Pixels from the left of your screen."},
                "y": {"type": "integer", "description": "Pixels from the top of your screen."},
                "button": {"type": "string", "enum": ["left", "right", "middle"], "description": "Default left."},
                "screenshot": args::screenshot_schema(),
            },
            "required": ["x", "y"],
        });
        ToolSpec::new(
            "mouse_down",
            format!(
                "Move the pointer to (x, y) and hold a mouse button down without releasing it \
                 (for mid-drag screenshots or pressing Escape while dragging). Finish with \
                 `mouse_up`. {}",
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
            let at = args::point(&args, "x", "y")?;
            let names = Button::ALL.map(Button::name);
            let button_name = args::choice(&args, "button", "left", &names)?;
            let button = Button::from_name(button_name).unwrap_or(Button::Left);
            Ok(match screen.act(Action::MouseDown { at, button }).await {
                Ok(()) => ToolOutput::text(format!(
                    "Pressed {} button at ({}, {}) (held).",
                    button.name(),
                    at.x,
                    at.y
                )),
                Err(e) => ToolOutput::error(format!("Couldn't press mouse button: {e}")),
            })
        })
    }
}
