//! `press_control`: press, fill, or upload files to an accessibility control by id or name.

use std::fs;
use std::path::Path;

use ports::{BoxFuture, ControlTarget, Screen};
use serde_json::{Map, Value, json};

use crate::args::{self, invalid};
use crate::recording;
use crate::registry::{CallError, Guard, Tool, ToolOutput, ToolSpec};

pub struct PressControl;

impl Tool for PressControl {
    fn name(&self) -> &'static str {
        "press_control"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based control number from the latest `controls` listing."
                },
                "name": {
                    "type": "string",
                    "description": "Control name to match (case-insensitive) when you don't pass `id`."
                },
                "text": {
                    "type": "string",
                    "description": "Fill an editable field with this text (\"\" clears it). Refused on password fields. Mutually exclusive with `files`."
                },
                "files": {
                    "type": "array",
                    "minItems": 1,
                    "items": {"type": "string"},
                    "description": "Absolute local file path(s) to upload to a browser `<input type=\"file\">` control in one call. Mutually exclusive with `text`."
                },
                "enter": {
                    "type": "boolean",
                    "default": false,
                    "description": "Press Return after filling `text`. Default false."
                },
                "screenshot": args::screenshot_schema(),
            }
        });
        ToolSpec::new(
            "press_control",
            format!(
                "Press a button, tab, link, checkbox or menu item — fill an editable \
                 field — or upload local file(s) to a web `<input type=\"file\">` — by \
                 `id` (from `controls`) or by `name`, on native apps and web pages. Pass \
                 `text` to fill a field (`enter: true` also presses Return), or `files` \
                 to set file input path(s) in one call. {}",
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
            let (output, _) = execute(screen, args).await?;
            Ok(output)
        })
    }

    fn call_guarded<'a>(
        &'a self,
        screen: &'a dyn Screen,
        guard: &'a Guard<'a>,
        mut args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            args::flag(&args, "screenshot")?;
            let original = args.clone();
            args.remove("screenshot");
            let (output, canonical_name) = execute(screen, args).await?;
            if !output.is_error
                && let Some(name) = canonical_name
                && let Some(rewritten) = recording::canonicalize_press_control(&original, &name)
            {
                guard.set_recorded_args(rewritten);
            }
            Ok(output)
        })
    }

    /// Keep only non-secret known arguments; redact `text`, log only count and
    /// basenames for `files`, and redact any unknown key so a misspelled key
    /// can never leak sensitive input or full paths to the action log.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        args.iter()
            .map(|(name, value)| {
                let kept = match name.as_str() {
                    "id" | "name" => value.clone(),
                    "enter" | "screenshot" if value.is_boolean() => value.clone(),
                    "files" => match value.as_array() {
                        Some(items) if items.iter().all(Value::is_string) => {
                            let names: Vec<&str> = items
                                .iter()
                                .filter_map(Value::as_str)
                                .map(|p| {
                                    Path::new(p)
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("")
                                })
                                .collect();
                            json!({"count": items.len(), "names": names})
                        }
                        _ => args::characters(value),
                    },
                    _ => args::characters(value),
                };
                (name.clone(), kept)
            })
            .collect()
    }
}

async fn execute(
    screen: &dyn Screen,
    args: Map<String, Value>,
) -> Result<(ToolOutput, Option<String>), CallError> {
    let id = match args.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n >= 1)
                .ok_or_else(|| invalid(format!("`id` must be a whole number >= 1, not {v}")))?,
        ),
    };
    let name = match args.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(other) => {
            return Err(invalid(format!(
                "`name` must be a non-empty string, not {other}"
            )));
        }
    };
    let target = match (id, name) {
        (Some(id), _) => ControlTarget::Id(id),
        (None, Some(name)) => ControlTarget::Name(name),
        (None, None) => {
            return Ok((
                ToolOutput::error("Pass `id` (from `controls`) or `name` to pick a control."),
                None,
            ));
        }
    };
    let text = match args.get("text") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            args::check_typable(s)?;
            Some(s.clone())
        }
        Some(other) => {
            return Err(invalid(format!("`text` must be a string, not {other}")));
        }
    };
    let files = parse_files(&args)?;
    let enter = args::flag(&args, "enter")?;
    if text.is_some() && files.is_some() {
        return Err(invalid("pass either `text` or `files`, not both"));
    }
    if enter && files.is_some() {
        return Err(invalid("`enter` can only be used with `text`, not `files`"));
    }
    if let Some(paths) = files {
        let canonical = match resolve_upload_files(&paths) {
            Ok(resolved) => resolved,
            Err(why) => return Ok((ToolOutput::error(why), None)),
        };
        return Ok(match screen.upload_files(target, canonical).await {
            Ok(done) => (ToolOutput::text(done.summary), done.canonical_name),
            Err(e) => (
                ToolOutput::error(format!("Couldn't upload files: {e}")),
                None,
            ),
        });
    }
    Ok(match screen.press_control(target, text, enter).await {
        Ok(done) => (ToolOutput::text(done.summary), done.canonical_name),
        Err(e) => (
            ToolOutput::error(format!("Couldn't press control: {e}")),
            None,
        ),
    })
}

fn parse_files(args: &Map<String, Value>) -> Result<Option<Vec<String>>, CallError> {
    match args.get("files") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return Err(invalid(
                    "`files` must be a non-empty list of absolute file paths",
                ));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(invalid(format!(
                        "each entry in `files` must be a file path string, not {item}"
                    )));
                };
                if s.trim().is_empty() || s.contains('\0') {
                    return Err(invalid(format!(
                        "each entry in `files` must be a valid non-empty path, not {s:?}"
                    )));
                }
                if !Path::new(s).is_absolute() {
                    return Err(invalid(format!(
                        "each entry in `files` must be an absolute path, not {s:?}"
                    )));
                }
                out.push(s.to_owned());
            }
            Ok(Some(out))
        }
        Some(other) => Err(invalid(format!(
            "`files` must be a non-empty list of absolute file paths, not {other}"
        ))),
    }
}

fn resolve_upload_files(paths: &[String]) -> Result<Vec<String>, String> {
    let mut resolved = Vec::with_capacity(paths.len());
    for raw in paths {
        let meta = match fs::metadata(raw) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("File not found: {raw}"));
            }
            Err(e) => {
                return Err(format!("Couldn't inspect file {raw}: {e}"));
            }
        };
        if !meta.is_file() {
            return Err(format!("Not a regular file: {raw}"));
        }
        let canonical =
            fs::canonicalize(raw).map_err(|e| format!("Couldn't resolve file path {raw}: {e}"))?;
        let canonical_str = canonical
            .to_str()
            .ok_or_else(|| format!("File path is not valid UTF-8: {raw}"))?;
        resolved.push(canonical_str.to_owned());
    }
    Ok(resolved)
}
