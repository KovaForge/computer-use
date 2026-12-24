//! A saved workflow: turning a session's recorded steps into one, and its
//! files (format version 1), both ways. Not a tool: `save_workflow` writes
//! through it and `run_workflow` loads through it, so the two can't
//! disagree on the format.
//!
//! A workflow is a folder in the store (`ports::Workflows`):
//! [`WORKFLOW_FILE`], one JSON object with its version, name, description,
//! inputs and steps, and `step-<i>.png` ([`image_file`]), the 64×64 RGBA
//! reference image of each step `i` (from 1) that has one.

use domain::workflows::WorkflowName;
use ports::{WorkflowStoreError, Workflows};
use serde_json::{Map, Value, json};

use crate::recording::{self, RecordedStep, Reference};

/// The format [`WORKFLOW_FILE`] is in.
pub(crate) const FORMAT_VERSION: u64 = 1;

/// The steps, inputs and description of a workflow, in its folder.
pub(crate) const WORKFLOW_FILE: &str = "workflow.json";

/// The longest a workflow's description may be, in characters.
pub(crate) const MAX_DESCRIPTION: usize = 200;

/// The longest an input's description may be, in characters.
pub(crate) const MAX_INPUT_DESCRIPTION: usize = 120;

/// The longest an input's name may be, in characters.
pub(crate) const MAX_INPUT_NAME: usize = 32;

/// The width and height of a reference image, in pixels.
const SIDE: u32 = 64;

/// A step's slots: (tool, argument) whose string is an input unless fixed.
/// No other argument ever becomes an input.
const SLOTS: [(&str, &str); 3] = [
    ("type", "text"),
    ("open_url", "url"),
    ("press_control", "text"),
];

/// The file of the reference image of workflow step `i` (from 1).
pub(crate) fn image_file(i: usize) -> String {
    format!("step-{i}.png")
}

/// The argument of a step of `tool` whose string can be an input, if any.
pub(crate) fn slot(tool: &str) -> Option<&'static str> {
    SLOTS
        .iter()
        .find_map(|(t, slot)| (*t == tool).then_some(*slot))
}

/// A recorded step's slot string, if it has one.
pub(crate) fn slot_text(step: &RecordedStep) -> Option<&str> {
    step.arguments.get(slot(&step.tool)?)?.as_str()
}

/// The input an argument's value stands for: `{"input": "<name>"}`.
pub(crate) fn input_of(value: &Value) -> Option<&str> {
    let object = value.as_object().filter(|o| o.len() == 1)?;
    object.get("input")?.as_str()
}

/// A workflow's inputs as the agent is shown them: each by its name and
/// its kind, and what it holds if it says, as a JSON string, every one
/// required.
pub(crate) fn describe_inputs(inputs: &[Input]) -> String {
    if inputs.is_empty() {
        return "none".to_owned();
    }
    inputs
        .iter()
        .map(|input| match &input.description {
            Some(description) => {
                format!(
                    "{} ({}: {})",
                    input.name,
                    input.kind.word(),
                    quoted(description)
                )
            }
            None => format!("{} ({})", input.name, input.kind.word()),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `text` as a JSON string: in double quotes, with `"` and `\` escaped, so
/// that it reads as data.
pub(crate) fn quoted(text: &str) -> String {
    Value::from(text).to_string()
}

/// 1 to [`MAX_INPUT_NAME`] lowercase ASCII letters, digits and `_`,
/// starting with a letter. The `text_N`, `url_N` and `secret_N` names of
/// unnamed inputs are such names too.
pub(crate) fn good_input_name(name: &str) -> bool {
    name.len() <= MAX_INPUT_NAME
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Whether `text` is 1 to `max` characters on one line: no control
/// characters, not only spaces.
pub(crate) fn one_line(text: &str, max: usize) -> bool {
    let count = text.chars().count();
    (1..=max).contains(&count) && !text.chars().any(char::is_control) && !text.trim().is_empty()
}

/// The name and description the agent gave the input made from a typed
/// text or URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Naming {
    /// The typed text or URL, as the step holds it.
    pub text: String,
    pub name: String,
    pub description: Option<String>,
}

/// What an input holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Typed text.
    Text,
    /// A page's URL.
    Url,
    /// Typed text or a URL the agent said is secret.
    Secret,
}

impl Kind {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Url => "url",
            Kind::Secret => "secret",
        }
    }

    fn parse(word: &str) -> Option<Kind> {
        [Kind::Text, Kind::Url, Kind::Secret]
            .into_iter()
            .find(|k| k.word() == word)
    }
}

/// One of a workflow's inputs. Every input is required: it holds nothing
/// of the string it was made from, and a run must give its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Input {
    /// The name the agent gave it, or `<kind>_<k>`.
    pub name: String,
    pub kind: Kind,
    /// What it holds, if the agent said.
    pub description: Option<String>,
}

/// One of a workflow's steps.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Step {
    /// The tool it calls, one of the recorded tools.
    pub tool: String,
    /// Its arguments, without `screenshot`; a slot that is an input holds
    /// `{"input": "<name>"}`.
    pub arguments: Map<String, Value>,
    /// Around its target, as it was recorded.
    pub reference: Option<Reference>,
}

/// A saved workflow.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Workflow {
    pub name: WorkflowName,
    pub description: String,
    /// Each once, in order of first use.
    pub inputs: Vec<Input>,
    /// In order, numbered from 1.
    pub steps: Vec<Step>,
}

/// What a workflow's listing shows of it, read from its [`WORKFLOW_FILE`]
/// alone.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Summary {
    pub name: WorkflowName,
    pub description: String,
    pub inputs: Vec<Input>,
}

/// A workflow's [`WORKFLOW_FILE`], checked but for its steps.
struct Checked {
    description: String,
    inputs: Vec<Input>,
    /// At most [`recording::MAX_STEPS`], each not yet read.
    steps: Vec<Value>,
}

/// Why a workflow couldn't be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LoadError {
    /// The store failed.
    Store(WorkflowStoreError),
    /// It is saved but can't be read: why, in words for the agent.
    Unreadable(String),
}

impl Workflow {
    /// The workflow that saving `steps` as `name` makes. A slot's string is
    /// a secret input if it equals an item of `secret`, kept as it is if it
    /// equals an item of `fixed` (the only way a slot's string is written),
    /// and otherwise an input of its slot's kind. Slots of one kind with
    /// equal strings share one input. An input made from the text of an
    /// item of `named` takes its name and description; any other is
    /// `<kind>_<k>`, the `k`th input of its kind.
    pub(crate) fn from_steps(
        name: WorkflowName,
        description: String,
        steps: &[RecordedStep],
        fixed: &[String],
        secret: &[String],
        named: &[Naming],
    ) -> Workflow {
        // Each input, with the string it was made from.
        let mut inputs: Vec<(Input, String)> = Vec::new();
        let mut saved = Vec::with_capacity(steps.len());
        for step in steps {
            let mut arguments = step.arguments.clone();
            arguments.remove("screenshot");
            let found = slot(&step.tool).and_then(|slot| {
                let text = arguments.get(slot)?.as_str()?.to_owned();
                Some((slot, text))
            });
            if let Some((slot, text)) = found {
                let kind = if secret.contains(&text) {
                    Some(Kind::Secret)
                } else if fixed.contains(&text) {
                    None
                } else if slot == "url" {
                    Some(Kind::Url)
                } else {
                    Some(Kind::Text)
                };
                if let Some(kind) = kind {
                    let known = inputs
                        .iter()
                        .find(|(input, from)| input.kind == kind && *from == text)
                        .map(|(input, _)| input.name.clone());
                    let input = match known {
                        Some(input) => input,
                        None => {
                            let k = inputs.iter().filter(|(i, _)| i.kind == kind).count() + 1;
                            let naming = named.iter().find(|n| n.text == text);
                            let input = match naming {
                                Some(naming) => naming.name.clone(),
                                None => format!("{}_{k}", kind.word()),
                            };
                            inputs.push((
                                Input {
                                    name: input.clone(),
                                    kind,
                                    description: naming.and_then(|n| n.description.clone()),
                                },
                                text,
                            ));
                            input
                        }
                    };
                    arguments.insert(slot.to_owned(), json!({ "input": input }));
                }
            }
            saved.push(Step {
                tool: step.tool.clone(),
                arguments,
                reference: step.reference.clone(),
            });
        }
        Workflow {
            name,
            description,
            inputs: inputs.into_iter().map(|(input, _)| input).collect(),
            steps: saved,
        }
    }

    /// The workflow's JSON document, as [`WORKFLOW_FILE`] holds it.
    pub(crate) fn document(&self) -> Value {
        let inputs: Vec<Value> = self
            .inputs
            .iter()
            .map(|input| {
                let mut entry = json!({ "name": input.name, "kind": input.kind.word() });
                if let Some(description) = &input.description {
                    entry["description"] = json!(description);
                }
                entry
            })
            .collect();
        let steps: Vec<Value> = (1..)
            .zip(&self.steps)
            .map(|(i, step)| {
                let mut entry = json!({ "tool": step.tool, "arguments": step.arguments });
                if let Some(reference) = &step.reference {
                    entry["reference"] = json!({
                        "left": reference.left,
                        "top": reference.top,
                        "image": image_file(i),
                    });
                }
                entry
            })
            .collect();
        json!({
            "version": FORMAT_VERSION,
            "name": self.name.as_str(),
            "description": self.description,
            "inputs": inputs,
            "steps": steps,
        })
    }

    /// Every file of the workflow, (name, bytes): [`WORKFLOW_FILE`], then
    /// each step's reference image. Fails only if an image can't be encoded.
    pub(crate) fn files(&self) -> Result<Vec<(String, Vec<u8>)>, String> {
        let document = serde_json::to_vec_pretty(&self.document())
            .map_err(|e| format!("can't write {WORKFLOW_FILE}: {e}"))?;
        let mut files = vec![(WORKFLOW_FILE.to_owned(), document)];
        for (i, step) in (1..).zip(&self.steps) {
            if let Some(reference) = &step.reference {
                let file = image_file(i);
                let png =
                    encode(&reference.rgba).map_err(|e| format!("can't write {file}: {e}"))?;
                files.push((file, png));
            }
        }
        Ok(files)
    }

    /// Workflow `name` from `store`; `None` if it isn't saved (no folder, or
    /// no [`WORKFLOW_FILE`] in it).
    pub(crate) fn load(
        store: &dyn Workflows,
        name: &WorkflowName,
    ) -> Result<Option<Workflow>, LoadError> {
        let Some(checked) = check(store, name, true)? else {
            return Ok(None);
        };
        let mut steps = Vec::with_capacity(checked.steps.len());
        for (i, step) in (1..).zip(&checked.steps) {
            steps.push(step_of(store, name, i, step, &checked.inputs)?);
        }
        Ok(Some(Workflow {
            name: name.clone(),
            description: checked.description,
            inputs: checked.inputs,
            steps,
        }))
    }

    /// What the listing shows of workflow `name`, with the checks of
    /// [`Workflow::load`] but for each step's: only [`WORKFLOW_FILE`] is
    /// read, no image. `None` if it isn't saved.
    pub(crate) fn summary(
        store: &dyn Workflows,
        name: &WorkflowName,
    ) -> Result<Option<Summary>, LoadError> {
        Ok(check(store, name, false)?.map(|checked| Summary {
            name: name.clone(),
            description: checked.description,
            inputs: checked.inputs,
        }))
    }
}

/// Shared error when neither HOME nor XDG_DATA_HOME is set.
pub(crate) const NO_STORE: &str =
    "there is nowhere to keep workflows: neither HOME nor XDG_DATA_HOME is set";

/// Parses the `name` argument of a workflow tool without repeating bad input.
pub(crate) fn parse_name(
    args: &Map<String, Value>,
) -> Result<WorkflowName, crate::registry::CallError> {
    let name = args.get("name").and_then(Value::as_str).unwrap_or_default();
    WorkflowName::parse(name).map_err(|e| crate::args::invalid(e.to_string()))
}

/// Workflow `name`'s [`WORKFLOW_FILE`] from `store`, its version,
/// description, inputs and number of steps checked; `None` if it isn't
/// saved.
fn check(
    store: &dyn Workflows,
    name: &WorkflowName,
    need_steps: bool,
) -> Result<Option<Checked>, LoadError> {
    let Some(bytes) = store.read(name, WORKFLOW_FILE).map_err(LoadError::Store)? else {
        return Ok(None);
    };
    let document: Value = serde_json::from_slice(&bytes)
        .map_err(|e| LoadError::Unreadable(format!("{WORKFLOW_FILE} is not JSON: {e}")))?;
    let Some(document) = document.as_object() else {
        return Err(LoadError::Unreadable(format!(
            "{WORKFLOW_FILE} is not a JSON object"
        )));
    };
    match document.get("version") {
        None => {
            return Err(LoadError::Unreadable(format!(
                "{WORKFLOW_FILE} doesn't say its format version"
            )));
        }
        Some(version) if version.as_u64() != Some(FORMAT_VERSION) => {
            return Err(LoadError::Unreadable(format!(
                "it is in format {version}; this hypr-computer reads format {FORMAT_VERSION}"
            )));
        }
        Some(_) => {}
    }
    let description = document
        .get("description")
        .and_then(Value::as_str)
        .ok_or_else(|| LoadError::Unreadable("it has no description".to_owned()))?;
    if !one_line(description, MAX_DESCRIPTION) {
        return Err(LoadError::Unreadable("it has a bad description".to_owned()));
    }
    let inputs = inputs_of(document).map_err(LoadError::Unreadable)?;
    let Some(steps) = document.get("steps").and_then(Value::as_array) else {
        return Err(LoadError::Unreadable("it has no list of steps".to_owned()));
    };
    if steps.len() > recording::MAX_STEPS {
        return Err(LoadError::Unreadable(format!(
            "it has more than {} steps",
            recording::MAX_STEPS
        )));
    }
    Ok(Some(Checked {
        description: description.to_owned(),
        inputs,
        steps: if need_steps {
            steps.clone()
        } else {
            Vec::new()
        },
    }))
}

/// A document's inputs.
fn inputs_of(document: &Map<String, Value>) -> Result<Vec<Input>, String> {
    let listed = match document.get("inputs") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(listed)) => listed,
        Some(_) => return Err("its inputs are not a list".to_owned()),
    };
    let mut inputs: Vec<Input> = Vec::with_capacity(listed.len());
    for (k, input) in (1..).zip(listed) {
        let bad = || format!("input {k} is not an input with a name and a kind");
        let name = input.get("name").and_then(Value::as_str).ok_or_else(bad)?;
        let kind = input
            .get("kind")
            .and_then(Value::as_str)
            .and_then(Kind::parse)
            .ok_or_else(bad)?;
        if !good_input_name(name) {
            return Err(format!("input {k} has a bad name"));
        }
        let description = match input.get("description") {
            None => None,
            Some(description) => Some(
                description
                    .as_str()
                    .filter(|d| one_line(d, MAX_INPUT_DESCRIPTION))
                    .ok_or_else(|| format!("input {k} has a bad description"))?
                    .to_owned(),
            ),
        };
        if inputs.iter().any(|i| i.name == name) {
            return Err(format!("input {name} is listed twice"));
        }
        inputs.push(Input {
            name: name.to_owned(),
            kind,
            description,
        });
    }
    Ok(inputs)
}

/// Step `i` of workflow `name`, whose inputs are `inputs`.
fn step_of(
    store: &dyn Workflows,
    name: &WorkflowName,
    i: usize,
    step: &Value,
    inputs: &[Input],
) -> Result<Step, LoadError> {
    let tool = step
        .get("tool")
        .and_then(Value::as_str)
        .ok_or_else(|| LoadError::Unreadable(format!("step {i} names no tool")))?;
    if !recording::records(tool) {
        return Err(LoadError::Unreadable(format!(
            "step {i}'s tool, {tool:?}, is not one a workflow can run"
        )));
    }
    let arguments = step
        .get("arguments")
        .and_then(Value::as_object)
        .ok_or_else(|| LoadError::Unreadable(format!("step {i} has no arguments")))?;
    for value in arguments.values() {
        if let Some(input) = input_of(value)
            && !inputs.iter().any(|known| known.name == input)
        {
            return Err(LoadError::Unreadable(format!(
                "step {i} uses input {input}, which the workflow doesn't list"
            )));
        }
    }
    let reference = match step.get("reference") {
        None | Some(Value::Null) => None,
        Some(reference) => Some(reference_of(store, name, i, reference)?),
    };
    Ok(Step {
        tool: tool.to_owned(),
        arguments: arguments.clone(),
        reference,
    })
}

/// Step `i`'s reference, with its image read from the store.
fn reference_of(
    store: &dyn Workflows,
    name: &WorkflowName,
    i: usize,
    reference: &Value,
) -> Result<Reference, LoadError> {
    let at = |member: &str| {
        reference
            .get(member)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    let (Some(left), Some(top), Some(image)) = (
        at("left"),
        at("top"),
        reference.get("image").and_then(Value::as_str),
    ) else {
        return Err(LoadError::Unreadable(format!(
            "step {i}'s reference has no left, top and image"
        )));
    };
    let png = store
        .read(name, image)
        .map_err(LoadError::Store)?
        .ok_or_else(|| LoadError::Unreadable(format!("step {i}'s image, {image}, is missing")))?;
    let rgba = recording::decode_rgba_exact(&png, SIDE).ok_or_else(|| {
        LoadError::Unreadable(format!(
            "step {i}'s image, {image}, is not a {SIDE}×{SIDE} PNG"
        ))
    })?;
    Ok(Reference { left, top, rgba })
}

/// `rgba`, 64×64 8-bit RGBA pixels, as a PNG.
fn encode(rgba: &[u8]) -> Result<Vec<u8>, png::EncodingError> {
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, SIDE, SIDE);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(rgba)?;
        writer.finish()?;
    }
    Ok(png)
}
