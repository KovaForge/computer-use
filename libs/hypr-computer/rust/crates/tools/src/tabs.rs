//! `tabs`: list open tabs in the browser on the agent's screen.

use ports::{BoxFuture, BrowserTab, Screen};
use serde_json::{Map, Value, json};

use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

pub struct Tabs;

impl Tool for Tabs {
    fn name(&self) -> &'static str {
        "tabs"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {}
        });
        ToolSpec::new(
            "tabs",
            "List the open tabs in the browser on your screen, with numbered ids, active \
             marker, title, and URL (and whether a tab is in a private window). Use \
             `tab` with an id or `match` (and optional `action: \"switch\"` or `\"close\"`) \
             to switch to or close a tab, or `open_url` with `new_tab: true` to open \
             another tab.",
            schema,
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
            Ok(match screen.tabs().await {
                Ok(tabs) if tabs.is_empty() => ToolOutput::text(
                    "No browser tabs are open. Call `open_url` to open a web page.",
                ),
                Ok(tabs) => {
                    let lines: Vec<String> = tabs.iter().map(format_tab).collect();
                    ToolOutput::text(lines.join("\n"))
                }
                Err(e) => ToolOutput::error(format!("Couldn't list browser tabs: {e}")),
            })
        })
    }
}

fn format_tab(tab: &BrowserTab) -> String {
    let active = if tab.active { " [active]" } else { "" };
    let private = if tab.private { " (private)" } else { "" };
    let url = BrowserTab::redact_url(&tab.url);
    format!("[{}]{active} {:?} {url}{private}", tab.id, tab.title)
}
