//! FORK PATCH: #3: `mouse_up`: release a held pointer button, optionally
//! moving to a point first.

use ports::{Action, BoxFuture, Button, Screen};
use serde_json::{Map, Value, json};

use crate::args::{self, invalid};
use crate::registry::{CallError, Tool, ToolOutput, ToolSpec};

pub struct MouseUp;

impl Tool for MouseUp {
    fn name(&self) -> &'static str {
        "mouse_up"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "x": {"type": "integer", "description": "Optional pixels from the left to move to before releasing."},
                "y": {"type": "integer", "description": "Optional pixels from the top to move to before releasing."},
                "button": {"type": "string", "enum": ["left", "right", "middle"], "description": "Default left."},
                "screenshot": args::screenshot_schema(),
            },
        });
        ToolSpec::new(
            "mouse_up",
            format!(
                "Release a mouse button held by `mouse_down` or `drag` with `release: false`. \
                 Pass both `x` and `y` to move before releasing, or omit both to release where \
                 the pointer already is. {}",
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
            let has_x = args.get("x").is_some_and(|v| !v.is_null());
            let has_y = args.get("y").is_some_and(|v| !v.is_null());
            let at = match (has_x, has_y) {
                (true, true) => Some(args::point(&args, "x", "y")?),
                (false, false) => None,
                _ => {
                    return Err(invalid(
                        "pass both `x` and `y` to move before releasing, or omit both",
                    ));
                }
            };
            let names = Button::ALL.map(Button::name);
            let button_name = args::choice(&args, "button", "left", &names)?;
            let button = Button::from_name(button_name).unwrap_or(Button::Left);
            Ok(match screen.act(Action::MouseUp { at, button }).await {
                Ok(()) => match at {
                    Some(pt) => ToolOutput::text(format!(
                        "Released {} button at ({}, {}).",
                        button.name(),
                        pt.x,
                        pt.y
                    )),
                    None => ToolOutput::text(format!("Released {} button.", button.name())),
                },
                Err(e) => ToolOutput::error(format!("Couldn't release mouse button: {e}")),
            })
        })
    }
}
