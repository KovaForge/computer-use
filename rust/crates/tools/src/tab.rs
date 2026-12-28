//! `tab`: switch to or close an open browser tab by id or substring match.

use ports::{BoxFuture, BrowserTab, Screen, TabSelector};
use serde_json::{Map, Value, json};

use crate::args::{self, invalid};
use crate::registry::{CallError, Tool, ToolOutput, ToolSpec};

pub struct Tab;

const ACTIONS: [&str; 2] = ["switch", "close"];

impl Tool for Tab {
    fn name(&self) -> &'static str {
        "tab"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based tab number from `tabs`."
                },
                "match": {
                    "type": "string",
                    "description": "Case-insensitive substring matching a tab's title or URL \
                                    when you don't pass `id`."
                },
                "action": {
                    "type": "string",
                    "enum": ACTIONS,
                    "default": "switch",
                    "description": "Action to perform on the matched tab: `switch` (default) \
                                    or `close`."
                },
                "screenshot": args::screenshot_schema(),
            }
        });
        ToolSpec::new(
            "tab",
            "Switch to or close an open browser tab by `id` (from `tabs`) or by `match` \
             (case-insensitive substring of title or URL). `action` is `switch` (default) \
             or `close`. Pass `screenshot: true` to include a screenshot after.",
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
            let id = match args.get("id") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .filter(|n| *n >= 1)
                        .ok_or_else(|| {
                            invalid(format!("`id` must be a whole number >= 1, not {v}"))
                        })?,
                ),
            };
            let query = match args.get("match") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
                Some(other) => {
                    return Err(invalid(format!(
                        "`match` must be a non-empty string, not {other}"
                    )));
                }
            };
            let action = args::choice(&args, "action", "switch", &ACTIONS)?;
            let close = action == "close";
            let selector = match (id, query) {
                (Some(_), Some(_)) => {
                    return Err(invalid("pass either `id` or `match`, not both"));
                }
                (Some(id), None) => TabSelector::Id(id),
                (None, Some(query)) => TabSelector::Match(query),
                (None, None) => {
                    return Ok(ToolOutput::error(
                        "Pass `id` (from `tabs`) or `match` to pick a tab.",
                    ));
                }
            };
            Ok(match screen.switch_tab(selector, close).await {
                Ok(tab) => ToolOutput::text(format_result(&tab, close)),
                Err(e) => {
                    let verb = if close { "close" } else { "switch" };
                    ToolOutput::error(format!("Couldn't {verb} tab: {e}"))
                }
            })
        })
    }

    /// Keep known non-secret arguments; redact any URL credentials or secret
    /// query parameters in `match`, and redact unknown keys or invalid values
    /// to their length.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        args.iter()
            .map(|(name, value)| {
                let kept = match name.as_str() {
                    "id" if value.is_number() => value.clone(),
                    "match" => match value.as_str() {
                        Some(s) => Value::String(BrowserTab::redact_url(s)),
                        None => args::characters(value),
                    },
                    "action" => match value.as_str() {
                        Some(a) if ACTIONS.contains(&a) => value.clone(),
                        _ => args::characters(value),
                    },
                    "screenshot" if value.is_boolean() => value.clone(),
                    _ => args::characters(value),
                };
                (name.clone(), kept)
            })
            .collect()
    }
}

fn format_result(tab: &BrowserTab, closed: bool) -> String {
    let verb = if closed { "Closed" } else { "Switched to" };
    let private = if tab.private { " (private)" } else { "" };
    let url = BrowserTab::redact_url(&tab.url);
    format!("{verb} tab [{}] {:?} {url}{private}.", tab.id, tab.title)
}
