//! `launch_app`: start an installed app on the agent's screen.

use ports::{AppCommand, BoxFuture, Launched, Screen};
use serde_json::{Map, Value, json};

use crate::args;
use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

pub struct LaunchApp;

impl Tool for LaunchApp {
    fn name(&self) -> &'static str {
        "launch_app"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "app": {
                    "type": "string",
                    "description": "The program: a name on PATH, like foot or pinta, or a path.",
                },
                "args": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Its arguments, one string each.",
                },
                "screenshot": args::screenshot_schema(),
            },
            "required": ["app"],
        });
        ToolSpec::new(
            "launch_app",
            "Start an installed app on your screen. Returns once its window is \
             there: it fills the screen, in front of any other. The app, and \
             everything it starts, ends with your session. Pass `screenshot: true` \
             to include a screenshot after it opens.",
            schema,
        )
    }

    fn effect(&self) -> Effect {
        Effect::Launch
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
            let program = args::string(&args, "app")?;
            let app = AppCommand {
                program: program.clone(),
                args: args::strings(&args, "args")?,
            };
            Ok(match screen.launch(app).await {
                Ok(Launched::Window { pid }) => ToolOutput::text(format!(
                    "Started {program} (pid {pid}); its window is on your screen."
                )),
                Ok(Launched::NoWindow { pid, waited }) => ToolOutput::text(format!(
                    "Started {program} (pid {pid}), but it opened no window within {}s. \
                     Take a screenshot to see whether it has since.",
                    waited.as_secs()
                )),
                Ok(Launched::Exited {
                    status,
                    failed,
                    output,
                }) => {
                    let said = if output.is_empty() {
                        String::new()
                    } else {
                        format!(" It printed:\n{output}")
                    };
                    if failed {
                        ToolOutput::error(format!(
                            "{program} exited ({status}) before it opened a window.{said}"
                        ))
                    } else {
                        ToolOutput::text(format!(
                            "{program} ran and exited ({status}), and no window opened.{said}"
                        ))
                    }
                }
                Ok(Launched::PasswordManager) => ToolOutput::error(format!(
                    "Refused: {program}'s window is a password manager's or a password \
                     prompt's, which agents may never see or use, so it was ended. Ask the user \
                     to do this part themselves."
                )),
                Err(e) => ToolOutput::error(format!("Couldn't start {program}: {e}")),
            })
        })
    }
}
