//! `downloads`: list browser downloads tracked in this session.

use std::time::Duration;

use ports::{BoxFuture, DownloadInfo, DownloadState, Screen};
use serde_json::{Map, Value, json};

use crate::args;
use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

pub struct Downloads;

const MAX_WAIT_MS: u32 = 30_000;

impl Tool for Downloads {
    fn name(&self) -> &'static str {
        "downloads"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "wait_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_WAIT_MS,
                    "default": 0,
                    "description": "Milliseconds to wait (0..30000, default 0) for in-flight \
                                    browser downloads to finish. Stops immediately if the user \
                                    stops you."
                }
            }
        });
        ToolSpec::new(
            "downloads",
            "List files downloaded by the browser in this session, with their filename, \
             state (`in_progress`, `completed`, `canceled`), size in bytes, and readable \
             local `path` on disk. Downloaded files survive session teardown (kept in your \
             state downloads folder with log retention). Pass `wait_ms` (0..30000) to wait \
             for in-flight downloads to finish.",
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
            let wait_ms = args::count(&args, "wait_ms", 0, (0, MAX_WAIT_MS))?;
            let wait = Duration::from_millis(u64::from(wait_ms));
            Ok(match screen.downloads(wait).await {
                Ok(list) if list.is_empty() => {
                    ToolOutput::text("No browser downloads in this session.")
                }
                Ok(list) => {
                    let lines: Vec<String> = list
                        .iter()
                        .enumerate()
                        .map(|(i, d)| format_download(i + 1, d))
                        .collect();
                    ToolOutput::text(lines.join("\n"))
                }
                Err(e) => ToolOutput::error(format!("Couldn't list downloads: {e}")),
            })
        })
    }
}

fn format_download(index: usize, d: &DownloadInfo) -> String {
    let bytes = match (d.state, d.total_bytes) {
        (DownloadState::InProgress, Some(total)) => {
            format!("{}/{} bytes", d.received_bytes, total)
        }
        _ => format!("{} bytes", d.received_bytes),
    };
    let mut line = format!("{index}. {:?} [{}] {bytes}", d.filename, d.state.word());
    if let Some(url) = &d.url {
        line.push_str(&format!(" ({url})"));
    }
    if let Some(path) = &d.path {
        line.push_str(&format!(" — path: {path}"));
    }
    line
}
