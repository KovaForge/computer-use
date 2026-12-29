//! `read_screen`: read, search, or paginate visible text of the front window via accessibility.

use ports::{BoxFuture, ReadTextQuery, Screen};
use serde_json::{Map, Value, json};

use crate::args;
use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

pub struct ReadScreen;

impl Tool for ReadScreen {
    fn name(&self) -> &'static str {
        "read_screen"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "find": {
                    "type": "string",
                    "description": "Case-insensitive substring filter over lines; returns matching lines plus surrounding `context` lines."
                },
                "context": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": ReadTextQuery::MAX_CONTEXT,
                    "default": ReadTextQuery::DEFAULT_CONTEXT,
                    "description": "Surrounding lines to include around each `find` match (0 to 10, default 2)."
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "default": 0,
                    "description": "Character offset to start reading from (default 0). Use to paginate long pages."
                },
                "max_chars": {
                    "type": "integer",
                    "minimum": ReadTextQuery::MIN_MAX_CHARS,
                    "maximum": ReadTextQuery::MAX_MAX_CHARS,
                    "default": ReadTextQuery::DEFAULT_MAX_CHARS,
                    "description": "Maximum characters to return (500 to 32000, default 16000)."
                }
            }
        });
        ToolSpec::new(
            "read_screen",
            "Read the visible text of the app or web page in front via its accessibility \
             tree (without taking a screenshot). Skips password fields and respects active \
             modal dialogs. Pass `find` (with optional `context`) to search long pages or \
             tables, or `offset`/`max_chars` to paginate. If the app publishes no \
             accessibility text, use `screenshot` instead.",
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
            let query = parse_query(&args)?;
            Ok(match screen.read_text_query(&query).await {
                Ok(Some(text)) => ToolOutput::text(text),
                Ok(None) => ToolOutput::text(
                    "The front app publishes no accessibility text. Use `screenshot` instead.",
                ),
                Err(e) => ToolOutput::error(format!("Couldn't read screen text: {e}")),
            })
        })
    }
}

fn parse_query(args: &Map<String, Value>) -> Result<ReadTextQuery, CallError> {
    let find = args::optional_string(args, "find")?;
    let context = args::count(
        args,
        "context",
        ReadTextQuery::DEFAULT_CONTEXT as u32,
        (0, ReadTextQuery::MAX_CONTEXT as u32),
    )? as usize;
    let offset = parse_offset(args)?;
    let max_chars = args::count(
        args,
        "max_chars",
        ReadTextQuery::DEFAULT_MAX_CHARS as u32,
        (
            ReadTextQuery::MIN_MAX_CHARS as u32,
            ReadTextQuery::MAX_MAX_CHARS as u32,
        ),
    )? as usize;
    Ok(ReadTextQuery {
        find,
        context,
        offset,
        max_chars,
    })
}

fn parse_offset(args: &Map<String, Value>) -> Result<usize, CallError> {
    match args.get("offset") {
        None | Some(Value::Null) => Ok(0),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| {
                args::invalid(format!(
                    "`offset` must be a whole number 0 or more, not {value}"
                ))
            }),
    }
}
