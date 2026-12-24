//! `batch`: several input actions in one call, in order, each made through
//! the guard as a call of its own, stopping at the first that fails.

use ports::{Action, AppCommand, BoxFuture, Launched, Png, Screen, ScreenError};
use serde_json::{Map, Value, json};

use crate::args::{self, invalid};
use crate::registry::{CallError, Guard, Tool, ToolOutput, ToolSpec};

pub struct Batch;

/// The tools a step can be.
const ACTIONS: [&str; 7] = [
    "click",
    "move",
    "type",
    "key",
    "scroll",
    "drag",
    "press_control",
];

/// The most steps one batch takes.
const MAX_STEPS: usize = 50;

/// One step: the tool it calls, and that call's arguments.
struct Step {
    action: &'static str,
    args: Map<String, Value>,
}

impl Tool for Batch {
    fn name(&self) -> &'static str {
        "batch"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_STEPS,
                    "description": "The actions, in order. Each is an object: `action` names \
                                    the tool, and its other members are that tool's own \
                                    arguments, e.g. {\"action\": \"click\", \"x\": 640, \"y\": \
                                    400}, {\"action\": \"type\", \"text\": \"Ada\"}, \
                                    {\"action\": \"press_control\", \"name\": \"Save\"}.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "action": {"type": "string", "enum": ACTIONS},
                        },
                        "required": ["action"],
                    },
                },
                "screenshot": args::screenshot_on_schema(),
            },
            "required": ["steps"],
        });
        ToolSpec::new(
            "batch",
            "Do several actions on your screen in one call, in order: click, move, \
             type, key, scroll, drag or press_control, each step with its tool's own \
             arguments. Use it whenever you know the next steps without looking in \
             between: filling in a form, typing then pressing a key, or going through \
             a menu. Stops at the first step that fails and says which. Ends with a \
             screenshot after the last step (`screenshot: false` leaves it out).",
            schema,
        )
    }

    fn call_guarded<'a>(
        &'a self,
        screen: &'a dyn Screen,
        guard: &'a Guard<'a>,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            let steps = steps(&args)?;
            for (n, step) in (1..).zip(&steps) {
                check(guard, n, step).await?;
            }
            let screenshot = args::flag_or(&args, "screenshot", true)?;
            // The batch gives no input itself: its turn ends here, so that
            // each step takes one of its own.
            if let Some(why) = screen.end_call().await {
                return Ok(ToolOutput::error(why));
            }
            let total = steps.len();
            let mut lines = Vec::with_capacity(total);
            let mut iter = steps.into_iter().enumerate().peekable();
            while let Some((idx, step)) = iter.next() {
                let n = idx + 1;
                let fast = match iter.peek().map(|(_, next)| next.action) {
                    Some(next) if matches!(step.action, "drag" | "move") => next != "press_control",
                    Some("key") if step.action == "key" && !may_navigate_key(&step.args) => true,
                    _ => false,
                };
                let output = match if fast {
                    guard.call_fast(step.action, step.args).await
                } else {
                    guard.call(step.action, step.args).await
                } {
                    Ok(output) => output,
                    Err(e) => ToolOutput::error(e.to_string()),
                };
                let text = output.joined_text().replace('\n', " ");
                lines.push(format!("Step {n} ({}): {text}", step.action));
                if output.is_error {
                    let left = total - n;
                    if left > 0 {
                        let (plural, verb) = if left == 1 {
                            ("", "wasn't")
                        } else {
                            ("s", "weren't")
                        };
                        lines.push(format!(
                            "The {left} step{plural} after step {n} {verb} run."
                        ));
                    }
                    return Ok(ToolOutput::error(lines.join("\n")));
                }
            }
            let output = ToolOutput::text(lines.join("\n"));
            Ok(if screenshot {
                guard.with_screenshot(output).await
            } else {
                output
            })
        })
    }

    /// Each step as its own tool keeps its arguments; a step that isn't one
    /// by its length only.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        let mut logged = Map::new();
        if let Some(steps) = args.get("steps") {
            let steps = match steps.as_array() {
                Some(steps) => Value::Array(steps.iter().map(logged_step).collect()),
                None => args::characters(steps),
            };
            logged.insert("steps".to_owned(), steps);
        }
        if let Some(screenshot) = args.get("screenshot") {
            let screenshot = match screenshot {
                Value::Bool(_) => screenshot.clone(),
                other => args::characters(other),
            };
            logged.insert("screenshot".to_owned(), screenshot);
        }
        logged
    }
}

fn logged_step(step: &Value) -> Value {
    let Ok(step) = parse(step) else {
        return args::characters(step);
    };
    let mut logged = Map::new();
    logged.insert("action".to_owned(), Value::from(step.action));
    if let Some(tool) = crate::registry::Registry::builtin().tool(step.action) {
        logged.extend(tool.logged(&step.args));
    }
    Value::Object(logged)
}

/// Whether a `key` step may submit a form, switch focus, or trigger navigation
/// (so the next step in a `batch` should wait for it to settle first).
fn may_navigate_key(args: &Map<String, Value>) -> bool {
    // FORK PATCH: #7: `key` is taken as `keys`, as the tool does.
    let Some(keys) = args
        .get("keys")
        .or_else(|| args.get("key"))
        .and_then(Value::as_str)
    else {
        return true;
    };
    keys.contains('+')
        || matches!(
            keys.to_ascii_lowercase().as_str(),
            "return" | "enter" | "kp_enter" | "tab" | "iso_left_tab" | "escape" | "esc"
        )
}

/// The batch's steps, each an input tool's call.
fn steps(args: &Map<String, Value>) -> Result<Vec<Step>, CallError> {
    let wrong = || invalid(format!("`steps` must be a list of 1 to {MAX_STEPS} steps"));
    let steps = args
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(wrong)?;
    if steps.is_empty() || steps.len() > MAX_STEPS {
        return Err(wrong());
    }
    (1..)
        .zip(steps)
        .map(|(n, step)| parse(step).map_err(|why| invalid(format!("step {n}: {why}"))))
        .collect()
}

/// A step's tool and arguments, or what is wrong with it.
fn parse(step: &Value) -> Result<Step, String> {
    let Some(step) = step.as_object() else {
        return Err(format!(
            "each step must be an object with an `action`, not {step}"
        ));
    };
    let action = match step.get("action") {
        Some(action) => ACTIONS
            .iter()
            .find(|a| action.as_str() == Some(**a))
            .ok_or_else(|| {
                format!(
                    "`action` must be one of {}, not {action}",
                    ACTIONS.join(", ")
                )
            })?,
        None => return Err("`action` is required".to_owned()),
    };
    if step.contains_key("screenshot") {
        return Err("a step doesn't take `screenshot`: give the batch's own \
                    `screenshot` to see the screen after the last step"
            .to_owned());
    }
    let mut args = step.clone();
    args.remove("action");
    Ok(Step { action, args })
}

/// Fails as bad arguments if step `n`'s tool would refuse its arguments,
/// whatever the screen: its tool runs on a screen that does nothing.
async fn check(guard: &Guard<'_>, n: usize, step: &Step) -> Result<(), CallError> {
    let Some(tool) = guard.tool(step.action) else {
        return Err(invalid(format!("step {n}: no tool `{}`", step.action)));
    };
    if step.action == "press_control"
        && step.args.get("id").is_none_or(Value::is_null)
        && step.args.get("name").is_none_or(Value::is_null)
    {
        return Err(invalid(format!(
            "step {n} (press_control): pass `id` or `name` to pick a control"
        )));
    }
    match tool.call(&Nothing, step.args.clone()).await {
        Err(CallError::InvalidArguments(why)) => {
            Err(invalid(format!("step {n} ({}): {why}", step.action)))
        }
        _ => Ok(()),
    }
}

/// A screen that takes every input and does nothing: what a step's tool runs
/// on to check its arguments.
struct Nothing;

impl Screen for Nothing {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async { Ok(Png(Vec::new())) })
    }

    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }

    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Err(ScreenError("nothing runs here".to_owned())) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn navigates(args: Value) -> bool {
        may_navigate_key(args.as_object().expect("an object"))
    }

    #[test]
    fn a_key_step_waits_the_same_however_it_is_spelt() {
        for name in ["keys", "key"] {
            assert!(!navigates(json!({name: "a"})), "{name}");
            assert!(navigates(json!({name: "Return"})), "{name}");
            assert!(navigates(json!({name: "ctrl+l"})), "{name}");
        }
        assert!(navigates(json!({"keys": "Tab", "key": "a"})));
        assert!(navigates(json!({})));
    }
}
