//! `save_workflow`: save the session's recorded steps as a named workflow,
//! which `run_workflow` can run again later without the model.

use domain::workflows::WorkflowName;
use ports::{BoxFuture, Screen};
use serde_json::{Map, Value, json};

use crate::args::{self, invalid};
use crate::recording::RecordedStep;
use crate::registry::{CallError, Effect, Guard, Tool, ToolOutput, ToolSpec};
use crate::workflow::{
    self, Input, MAX_DESCRIPTION, MAX_INPUT_DESCRIPTION, MAX_INPUT_NAME, NO_STORE, Naming,
    Workflow, good_input_name,
};

pub struct SaveWorkflow;

/// What a call asks for, its arguments checked.
struct Request {
    name: WorkflowName,
    description: String,
    from_step: u64,
    fixed: Vec<String>,
    secret: Vec<String>,
}

impl Tool for SaveWorkflow {
    fn name(&self) -> &'static str {
        "save_workflow"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "The workflow's name: 1 to 64 ASCII letters, digits, '.', '_' \
                                    and '-', starting with a letter or a digit. Saving under a \
                                    name that exists replaces that workflow.",
                },
                "description": {
                    "type": "string",
                    "description": "What the workflow does, in one line of at most 200 \
                                    characters, so an agent can tell when it fits a task.",
                },
                "from_step": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "The first of your session's recorded steps to save: each \
                                    action that worked is a step, numbered from 1; its answer \
                                    ends with its number, as in (step 7). Default 1.",
                },
                "fixed": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Typed texts or URLs to keep as they are in every run. Every \
                                    other one becomes an input that a run can change.",
                },
                "secret": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Typed texts or URLs, such as passwords, never to write \
                                    down: each becomes an input that every run must give.",
                },
                "inputs": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "text": {
                                "type": "string",
                                "description": "A typed text or URL in the steps saved.",
                            },
                            "name": {
                                "type": "string",
                                "description": "The name of the input made from it: 1 to 32 \
                                                lowercase letters, digits and '_', starting \
                                                with a letter.",
                            },
                            "description": {
                                "type": "string",
                                "description": "What the input holds, in one line of at most \
                                                120 characters.",
                            },
                        },
                        "required": ["text", "name"],
                        "additionalProperties": false,
                    },
                    "description": "Names for the inputs: each item gives `text`, a typed text \
                                    or URL of the steps saved; `name`, the name of the input \
                                    made from it; and maybe `description`, what that input \
                                    holds. Inputs not named here are called text_1, url_1, \
                                    secret_1, ...",
                },
            },
            "required": ["name", "description"],
            "additionalProperties": false,
        });
        ToolSpec::new(
            "save_workflow",
            "Save the steps you did in this session (each action that worked: \
             click, type, key, open_url, ...) as a named workflow, so that \
             `run_workflow` can do them again later without deciding each step. \
             Typed texts and URLs become the workflow's inputs, unless listed in \
             `fixed`; those in `secret` are never written, and every run must give \
             them. Use `from_step` to leave out the steps before the task began: \
             each action's answer ends with its step number, as in (step 7). Name \
             each input with `inputs`, and say what it holds, so that another agent \
             can match a task to it.",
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
            let session = guard.session();
            let request = request(&args)?;
            let recorded = session
                .recording()
                .map(|recording| recording.steps())
                .unwrap_or_default();
            let steps: Vec<_> = recorded
                .iter()
                .filter(|step| step.number >= request.from_step)
                .cloned()
                .collect();
            for (list, items) in [("fixed", &request.fixed), ("secret", &request.secret)] {
                for (i, item) in (1..).zip(items.iter()) {
                    let matched = steps
                        .iter()
                        .any(|step| workflow::slot_text(step) == Some(item.as_str()));
                    if !matched {
                        return Err(invalid(format!(
                            "item {i} of `{list}` matches no typed text or URL in the steps \
                             saved"
                        )));
                    }
                }
            }
            if let Some(recording) = session.recording()
                && request.fixed.iter().any(|item| recording.is_secret(item))
            {
                return Err(invalid(
                    "a secret from a replayed workflow can't be saved in `fixed`",
                ));
            }
            let mut effective_secret = request.secret.clone();
            if let Some(recording) = session.recording() {
                for secret in recording.tainted_secrets() {
                    if !effective_secret.contains(&secret) {
                        effective_secret.push(secret);
                    }
                }
            }
            let named = namings(&args, &steps, &request.fixed, &effective_secret)?;
            let Some(store) = session.workflows() else {
                return Ok(ToolOutput::error(NO_STORE));
            };
            let (Some(first), Some(last)) = (steps.first(), steps.last()) else {
                return Ok(ToolOutput::error(nothing_to_save(
                    request.from_step,
                    &recorded,
                )));
            };
            let numbers = (first.number, last.number);
            let name = request.name.clone();
            let workflow = Workflow::from_steps(
                request.name,
                request.description,
                &steps,
                &request.fixed,
                &effective_secret,
                &named,
            );
            let saved = workflow
                .files()
                .and_then(|files| store.save(&name, files).map_err(|e| e.to_string()));
            Ok(match saved {
                Ok(replaced) => ToolOutput::text(saved_text(
                    replaced,
                    &name,
                    numbers,
                    workflow.steps.len(),
                    &workflow.inputs,
                )),
                Err(why) => ToolOutput::error(format!("can't save workflow \"{name}\": {why}")),
            })
        })
    }

    /// The texts in `fixed` and `secret`, and each `text` of `inputs`, are
    /// kept by their length only.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        let mut logged = args.clone();
        for key in ["fixed", "secret"] {
            if let Some(list) = logged.get_mut(key) {
                *list = match list.as_array() {
                    Some(items) => Value::Array(items.iter().map(args::characters).collect()),
                    None => args::characters(list),
                };
            }
        }
        if let Some(list) = logged.get_mut("inputs") {
            *list = match list.as_array() {
                Some(items) => Value::Array(
                    items
                        .iter()
                        .map(|item| match item.as_object() {
                            Some(object) => {
                                let mut object = object.clone();
                                if let Some(text) = object.get_mut("text") {
                                    *text = args::characters(text);
                                }
                                Value::Object(object)
                            }
                            None => args::characters(item),
                        })
                        .collect(),
                ),
                None => args::characters(list),
            };
        }
        logged
    }
}

/// The call's arguments, checked in order.
fn request(args: &Map<String, Value>) -> Result<Request, CallError> {
    let name = workflow::parse_name(args)?;
    let description = args
        .get("description")
        .and_then(Value::as_str)
        .filter(|d| workflow::one_line(d, MAX_DESCRIPTION))
        .ok_or_else(|| {
            invalid(format!(
                "`description` must be 1 to {MAX_DESCRIPTION} characters on one line, saying \
                 what the workflow does"
            ))
        })?
        .to_owned();
    let from_step = match args.get("from_step") {
        None | Some(Value::Null) => 1,
        Some(value) => value
            .as_u64()
            .filter(|n| *n >= 1)
            .ok_or_else(|| invalid("`from_step` must be a whole number from 1"))?,
    };
    let fixed = args::strings(args, "fixed")?;
    let secret = args::strings(args, "secret")?;
    if fixed.iter().any(|f| secret.contains(f)) {
        return Err(invalid("a text can't be both fixed and secret"));
    }
    Ok(Request {
        name,
        description,
        from_step,
        fixed,
        secret,
    })
}

/// The call's `inputs`, checked in item order against the steps saved and
/// the call's `fixed` and `secret`.
fn namings(
    args: &Map<String, Value>,
    steps: &[RecordedStep],
    fixed: &[String],
    secret: &[String],
) -> Result<Vec<Naming>, CallError> {
    let items = match args.get("inputs") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(bad_inputs()),
    };
    // The shape of every item first: (text, name, description as sent).
    let mut shaped = Vec::with_capacity(items.len());
    for item in items {
        let object = item.as_object().ok_or_else(bad_inputs)?;
        let text = object.get("text").and_then(Value::as_str);
        let name = object.get("name").and_then(Value::as_str);
        let (Some(text), Some(name)) = (text, name) else {
            return Err(bad_inputs());
        };
        let description = object.get("description").filter(|d| !d.is_null());
        shaped.push((text, name, description));
    }
    let mut named: Vec<Naming> = Vec::with_capacity(shaped.len());
    for (i, (text, name, description)) in (1..).zip(shaped) {
        if !good_input_name(name) {
            return Err(invalid(format!(
                "item {i} of `inputs`: `name` must be 1 to {MAX_INPUT_NAME} lowercase letters, \
                 digits and '_', starting with a letter"
            )));
        }
        if unnamed_name(name) {
            return Err(invalid(format!(
                "item {i} of `inputs`: `name` can't look like text_1, url_1 or secret_1, the \
                 names unnamed inputs get"
            )));
        }
        let description = match description {
            None => None,
            Some(description) => Some(
                description
                    .as_str()
                    .filter(|d| workflow::one_line(d, MAX_INPUT_DESCRIPTION))
                    .ok_or_else(|| {
                        invalid(format!(
                            "item {i} of `inputs`: `description` must be 1 to \
                             {MAX_INPUT_DESCRIPTION} characters on one line"
                        ))
                    })?
                    .to_owned(),
            ),
        };
        let slots: Vec<&str> = steps
            .iter()
            .filter(|step| workflow::slot_text(step) == Some(text))
            .map(|step| step.tool.as_str())
            .collect();
        if slots.is_empty() {
            return Err(invalid(format!(
                "item {i} of `inputs` matches no typed text or URL in the steps saved"
            )));
        }
        if fixed.iter().any(|f| f == text) {
            return Err(invalid(format!(
                "item {i} of `inputs` is in `fixed`, so it is not an input"
            )));
        }
        let typed = slots
            .iter()
            .any(|tool| workflow::slot(tool) == Some("text"));
        let opened = slots.iter().any(|tool| workflow::slot(tool) == Some("url"));
        if typed && opened && !secret.iter().any(|s| s == text) {
            return Err(invalid(format!(
                "item {i} of `inputs` is both a typed text and a URL, so one name can't cover \
                 it"
            )));
        }
        if let Some(j) = (1..)
            .zip(&named)
            .find_map(|(j, n)| (n.text == text).then_some(j))
        {
            return Err(invalid(format!(
                "items {j} and {i} of `inputs` have the same text"
            )));
        }
        if let Some(j) = (1..)
            .zip(&named)
            .find_map(|(j, n)| (n.name == name).then_some(j))
        {
            return Err(invalid(format!(
                "items {j} and {i} of `inputs` have the same name"
            )));
        }
        named.push(Naming {
            text: text.to_owned(),
            name: name.to_owned(),
            description,
        });
    }
    Ok(named)
}

fn bad_inputs() -> CallError {
    invalid(
        "`inputs` must be a list of objects, each with a `text`, a `name` and maybe a \
         `description`",
    )
}

/// Whether `name` is `text_N`, `url_N` or `secret_N`: a name an unnamed
/// input gets.
fn unnamed_name(name: &str) -> bool {
    ["text_", "url_", "secret_"].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
    })
}

/// Why there is nothing to save from step `from_step`, given the steps the
/// session holds.
fn nothing_to_save(from_step: u64, recorded: &[RecordedStep]) -> String {
    match (recorded.first(), recorded.last()) {
        (Some(first), Some(last)) => format!(
            "there are no recorded steps from step {from_step}: this session holds steps {} to \
             {}",
            first.number, last.number
        ),
        _ => "this session has no recorded steps to save".to_owned(),
    }
}

/// The answer to a save that worked.
fn saved_text(
    replaced: bool,
    name: &WorkflowName,
    (first, last): (u64, u64),
    count: usize,
    inputs: &[Input],
) -> String {
    format!(
        "{} workflow \"{name}\": {count} step{} (session steps {first} to {last})\ninputs: {}",
        if replaced { "replaced" } else { "saved" },
        if count == 1 { "" } else { "s" },
        workflow::describe_inputs(inputs),
    )
}
