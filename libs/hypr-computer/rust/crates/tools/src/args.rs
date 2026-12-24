//! Reading a tool's arguments. Not a tool: the helpers the tools share. A
//! wrong argument is a [`CallError::InvalidArguments`] that says what to send.

use ports::Point;
use serde_json::{Map, Value, json};

use crate::registry::CallError;

/// How the action log keeps a value it mustn't: its length, as
/// `{"characters": N}`. A string's length is in characters (Unicode scalar
/// values); anything else's, in characters of its JSON.
pub fn characters(value: &Value) -> Value {
    let n = match value {
        Value::String(s) => s.chars().count(),
        other => other.to_string().chars().count(),
    };
    json!({"characters": n})
}

pub(crate) fn invalid(why: impl Into<String>) -> CallError {
    CallError::InvalidArguments(why.into())
}

/// Shared concise suffix for input tool descriptions (mentions `screenshot` and `batch`).
pub(crate) const INPUT_HINT: &str = "Pass `screenshot: true` to include a screenshot after. Use `batch` for several actions in a row.";

/// FORK PATCH: #5: [`INPUT_HINT`] when screenshots after actions are on.
pub(crate) const INPUT_HINT_SHOT_ON: &str = "It ends with a screenshot (`screenshot: false` leaves it out). Use `batch` for several actions in a row.";

pub fn string(args: &Map<String, Value>, name: &str) -> Result<String, CallError> {
    match args.get(name) {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
        Some(other) => Err(invalid(format!(
            "`{name}` must be a non-empty string, not {other}"
        ))),
        None => Err(invalid(format!("`{name}` is required"))),
    }
}

/// An optional trimmed string; empty or whitespace-only becomes `None`.
pub fn optional_string(args: &Map<String, Value>, name: &str) -> Result<Option<String>, CallError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok((!s.trim().is_empty()).then(|| s.clone())),
        Some(other) => Err(invalid(format!("`{name}` must be a string, not {other}"))),
    }
}

/// Ensures `text` contains no control characters other than `\n` and `\t`.
pub fn check_typable(text: &str) -> Result<(), CallError> {
    if let Some(c) = text
        .chars()
        .find(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(invalid(format!(
            "`text` has the control character {c:?}; only \\n and \\t are allowed"
        )));
    }
    Ok(())
}

/// An optional list of strings; none given is an empty list.
pub fn strings(args: &Map<String, Value>, name: &str) -> Result<Vec<String>, CallError> {
    let wrong = || invalid(format!("`{name}` must be a list of strings"));
    match args.get(name) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned).ok_or_else(wrong))
            .collect(),
        Some(_) => Err(wrong()),
    }
}

/// A required coordinate: a whole number of pixels, 0 or more. A fraction is
/// refused, not rounded to a pixel the agent didn't name.
pub fn coordinate(args: &Map<String, Value>, name: &str) -> Result<u32, CallError> {
    let value = args
        .get(name)
        .ok_or_else(|| invalid(format!("`{name}` is required")))?;
    value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| {
            invalid(format!(
                "`{name}` must be a whole number of pixels, 0 or more, not {value}"
            ))
        })
}

/// The point at the coordinates `x` and `y` name.
pub fn point(args: &Map<String, Value>, x: &str, y: &str) -> Result<Point, CallError> {
    Ok(Point {
        x: coordinate(args, x)?,
        y: coordinate(args, y)?,
    })
}

/// An optional whole number from `min` to `max`.
pub fn count(
    args: &Map<String, Value>,
    name: &str,
    default: u32,
    (min, max): (u32, u32),
) -> Result<u32, CallError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| {
                invalid(format!(
                    "`{name}` must be a whole number from {min} to {max}, not {value}"
                ))
            }),
    }
}

/// One of `choices`, or `default` if not given.
pub fn choice<'a>(
    args: &Map<String, Value>,
    name: &str,
    default: &'a str,
    choices: &[&'a str],
) -> Result<&'a str, CallError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => choices
            .iter()
            .find(|c| value.as_str() == Some(**c))
            .copied()
            .ok_or_else(|| {
                invalid(format!(
                    "`{name}` must be one of {}, not {value}",
                    choices.join(", ")
                ))
            }),
    }
}

/// An optional true or false; none given is `false`.
pub fn flag(args: &Map<String, Value>, name: &str) -> Result<bool, CallError> {
    flag_or(args, name, false)
}

/// An optional true or false; none given is `default`.
pub fn flag_or(args: &Map<String, Value>, name: &str, default: bool) -> Result<bool, CallError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(other) => Err(invalid(format!(
            "`{name}` must be true or false, not {other}"
        ))),
    }
}

/// The `screenshot` argument of a tool that takes it, as its schema says it.
pub fn screenshot_schema() -> Value {
    json!({
        "type": "boolean",
        "default": false,
        "description": "Also return a screenshot of your screen taken after the action, \
                        so you see its result without another call. Default false.",
    })
}

/// The `screenshot` argument of a tool that shows the screen unless told not
/// to, as its schema says it.
pub fn screenshot_on_schema() -> Value {
    json!({
        "type": "boolean",
        "default": true,
        "description": "End with a screenshot of your screen taken after the action, so you \
                        see its result without another call. On by default; pass false to \
                        leave it out.",
    })
}
