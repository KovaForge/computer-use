//! `forget_workflow`: delete a saved workflow and its reference images.

use ports::{BoxFuture, Screen};
use serde_json::{Map, Value, json};

use crate::args::invalid;
use crate::registry::{CallError, Effect, Guard, Tool, ToolOutput, ToolSpec};
use crate::workflow::{self, NO_STORE};

pub struct ForgetWorkflow;

impl Tool for ForgetWorkflow {
    fn name(&self) -> &'static str {
        "forget_workflow"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "The name of the saved workflow to forget.",
                },
            },
            "required": ["name"],
            "additionalProperties": false,
        });
        ToolSpec::new(
            "forget_workflow",
            "Delete a saved workflow and its reference images. This is final: \
             the name is free to save again, but the workflow can't be brought back.",
            schema,
        )
    }

    fn effect(&self) -> Effect {
        Effect::Unchecked
    }

    fn call_guarded<'a>(
        &'a self,
        _screen: &'a dyn Screen,
        guard: &'a Guard<'a>,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            if let Some(extra) = args.keys().find(|k| *k != "name") {
                return Err(invalid(format!(
                    "`{extra}` isn't an argument of forget_workflow: it takes only `name`"
                )));
            }
            let name = workflow::parse_name(&args)?;
            let Some(store) = guard.session().workflows() else {
                return Ok(ToolOutput::error(NO_STORE));
            };
            Ok(match store.forget(&name) {
                Ok(true) => ToolOutput::text(format!(
                    "forgot workflow \"{name}\" and its reference images"
                )),
                Ok(false) => ToolOutput::error(format!("there is no saved workflow \"{name}\"")),
                Err(why) => ToolOutput::error(format!("can't forget workflow \"{name}\": {why}")),
            })
        })
    }
}
