//! What a `batch` call's reply says, read from the raw JSON-RPC response.
//! Needs nothing but serde_json, so any test binary can use it; the
//! interface is at the top of `spec138/mod.rs`.

// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

use serde_json::{Value, json};

/// The most steps one batch takes.
pub const MAX_STEPS: usize = 50;

/// The tools a step can be, as its `action`.
pub const ACTIONS: [&str; 9] = [
    "click",
    "move",
    "type",
    "key",
    "scroll",
    "drag",
    "press_control",
    "wait_for",
    "focus_window",
];

/// A batch's arguments: these steps, and `screenshot: false`, so the reply
/// has just what the steps said (a batch's `screenshot` is on by default,
/// #178-4; the tests that look at the image don't use this).
pub fn batch(steps: Value) -> Value {
    json!({ "steps": steps, "screenshot": false })
}

/// Whether the call failed: a protocol error or a tool error.
pub fn is_error(raw: &Value) -> bool {
    raw.get("error").is_some() || raw["result"]["isError"] == json!(true)
}

/// Whether the call failed as a tool (`isError: true`), not a protocol error.
pub fn is_tool_error(raw: &Value) -> bool {
    raw.get("error").is_none() && raw["result"]["isError"] == json!(true)
}

/// Every piece of text the agent was given, the protocol error's included.
pub fn text(raw: &Value) -> String {
    let mut text = String::new();
    if let Some(msg) = raw["error"]["message"].as_str() {
        text.push_str(msg);
    }
    if let Some(data) = raw["error"].get("data").filter(|d| !d.is_null()) {
        text.push('\n');
        text.push_str(&data.to_string());
    }
    if let Some(content) = raw["result"]["content"].as_array() {
        for block in content {
            if let Some(t) = block["text"].as_str() {
                text.push('\n');
                text.push_str(t);
            }
        }
    }
    text
}

/// How many image blocks the reply has.
pub fn images(raw: &Value) -> usize {
    raw["result"]["content"]
        .as_array()
        .map_or(0, |c| c.iter().filter(|b| b["type"] == "image").count())
}

/// One `Step N (ACTION): TEXT` line of a reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepLine {
    pub n: usize,
    pub action: String,
    pub text: String,
}

/// The reply's step lines, in the order given.
pub fn step_lines(raw: &Value) -> Vec<StepLine> {
    text(raw)
        .lines()
        .filter_map(|line| {
            let rest = line.trim_start().strip_prefix("Step ")?;
            let (n, rest) = rest.split_once(' ')?;
            let n: usize = n.parse().ok()?;
            let rest = rest.strip_prefix('(')?;
            let (action, rest) = rest.split_once("):")?;
            Some(StepLine {
                n,
                action: action.to_owned(),
                text: rest.trim().to_owned(),
            })
        })
        .collect()
}

/// The step numbers of the reply's step lines, in order.
pub fn step_numbers(raw: &Value) -> Vec<usize> {
    step_lines(raw).iter().map(|l| l.n).collect()
}

/// The line of step `n`; fails the test if there's none.
#[track_caller]
pub fn step_line(raw: &Value, n: usize) -> StepLine {
    step_lines(raw)
        .into_iter()
        .find(|l| l.n == n)
        .unwrap_or_else(|| panic!("the reply has no line \"Step {n} (...): ...\": {raw}"))
}

/// Whether `text` names step `n` ("step 3", any case), not as part of a
/// longer number ("step 30").
pub fn names_step(text: &str, n: usize) -> bool {
    let lower = text.to_lowercase();
    let needle = format!("step {n}");
    lower.match_indices(&needle).any(|(i, _)| {
        !lower[i + needle.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })
}

/// Whether `text` has `word` in it, not as part of a longer word.
pub fn mentions(text: &str, word: &str) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + word.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}
