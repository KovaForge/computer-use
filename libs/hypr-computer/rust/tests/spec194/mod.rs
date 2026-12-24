//! Helpers for the tests of #194 ("Workflows 2/7: save_workflow and the
//! workflow store", part of #192), written from the spec by an independent
//! test agent. Builds on #193's recording (spec193/mod.rs: `Recording`,
//! `RecordedStep`, `Reference`, `Admit::recording`).
//!
//! This doc also defines what #195 (`run_workflow`, spec195/) and #197
//! (`forget_workflow`, spec197/) share: the store, the file format, workflow
//! names, input names and the texts they have in common. Those docs refer
//! here and don't repeat it. A test file that includes spec195 or spec197
//! includes this one too, as `mod spec194;` at its root.
//!
//! # Files each lane owns
//!
//! A lane creates or edits only its own files. The store is #194's alone:
//! #195 and #197 call it and never change it.
//!
//! **#194 (this one)**:
//! - `crates/domain/src/workflows.rs` (new): `WorkflowName`, `BadName`.
//!   `crates/domain/src/lib.rs`: its `pub mod` line.
//! - `crates/domain/src/paths.rs`: `workflows_dir`.
//! - `crates/ports/src/lib.rs`: the `Workflows` trait and `WorkflowStoreError`.
//! - `crates/adapters/src/workflows.rs` (new): `WorkflowStore`.
//!   `crates/adapters/src/lib.rs`: its `pub mod` line.
//! - `crates/tools/src/workflow.rs` (new, not a tool): the file format, both
//!   ways, and turning recorded steps into a workflow. Private to `tools`;
//!   `run_workflow` loads through it.
//! - `crates/tools/src/save_workflow.rs` (new): the tool.
//! - `crates/tools/src/lib.rs`: the `mod` lines of those two.
//! - `crates/tools/src/registry.rs`: the shared changes all three tools need
//!   (below: `ToolSpec::description` as a `Cow`, `Tool::spec_for`,
//!   `Registry::list_for`, `Effect::Unchecked`, `Admit::workflows`), and
//!   save_workflow's line in `TOOLS`. Every existing tool file's
//!   `description: "…"` becomes `description: "…".into()`, as the `Cow`
//!   needs; nothing else in those files changes.
//! - `crates/tools/Cargo.toml` (only if the PNG encoder needs a feature).
//! - `crates/daemon/src/main.rs`, `serve.rs`, `owner.rs`: one store per
//!   daemon, handed to every session's `Gate`. `crates/daemon/src/mcp.rs`:
//!   `list_tools` calls `Registry::list_for` (nothing else in it).
//!
//! **Test agent**: `rust/tests/spec194/` (with `fake.rs`, a session and
//! screen for driving the registry, which a test file includes beside this
//! one; this file itself needs no implementation), `rust/tests/tests/save_workflow_spec.rs`,
//! `rust/tests/tests/workflow_store_spec.rs`,
//! `rust/tests/tests/save_workflow_disk_spec.rs`, and the `TOOLS_NOT_A_TOOL`
//! line of `rust/tests/tests/architecture.rs` (it gains `workflow.rs`).
//!
//! # Where workflows are kept
//!
//! `domain::paths::workflows_dir(xdg_data_home, home) -> Option<PathBuf>`:
//! `$XDG_DATA_HOME/hypr-computer/workflows`, or
//! `~/.local/share/hypr-computer/workflows` when `XDG_DATA_HOME` is unset,
//! empty or not absolute; `None` when neither gives an absolute path. The same
//! rule as `profiles_dir` ([`workflows_dir`] is the rule). The daemon makes
//! one store from it at start; without one it still runs, and
//! `save_workflow` says [`NO_STORE`].
//!
//! One folder per workflow, named by its name:
//!
//! ```text
//! workflows/                 0700
//!   <name>/                  0700
//!     workflow.json          0600   the steps, inputs and description
//!     step-<i>.png           0600   step i's reference image, if it has one
//! ```
//!
//! `hypr-computer/` and `workflows/` are made 0700 when missing, and set to
//! 0700 when they exist with another mode (as `ProfileStore` does); the
//! modes are exact, whatever the umask. Only a real folder with a valid name
//! is a workflow: a link, a file, a hidden entry or one with a bad name is
//! not, and nothing reads, lists or deletes it.
//!
//! # Workflow names
//!
//! `domain::workflows::WorkflowName`: 1 to [`MAX_NAME`] ASCII letters,
//! digits, '.', '_' and '-', the first a letter or a digit ([`valid_name`]
//! is the rule): always one plain, visible file name. Case counts. The same
//! rule and shape as `domain::profiles::ProfileName`:
//!
//! ```ignore
//! pub struct WorkflowName(String); // Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash
//! impl WorkflowName {
//!     pub fn parse(name: &str) -> Result<WorkflowName, BadName>;
//!     pub fn as_str(&self) -> &str;
//! }
//! impl Display for WorkflowName; // the name
//! pub struct BadName(()); // Display: [`BAD_NAME`]; never repeats the string
//! ```
//!
//! # The store
//!
//! A port, so `tools` never touches the disk itself:
//!
//! ```ignore
//! // ports
//! /// Why the store failed, in words for the agent.
//! #[derive(Clone, Debug, PartialEq, Eq)]
//! pub struct WorkflowStoreError(pub String); // + Display, Error
//!
//! /// The saved workflows: each a folder of files, by name.
//! pub trait Workflows: Send + Sync {
//!     /// Every workflow's name, sorted (byte order).
//!     fn names(&self) -> Result<Vec<WorkflowName>, WorkflowStoreError>;
//!     /// File `file` of workflow `name`; `None` if either is missing.
//!     fn read(&self, name: &WorkflowName, file: &str)
//!         -> Result<Option<Vec<u8>>, WorkflowStoreError>;
//!     /// Makes workflow `name` exactly these files (name, bytes), replacing
//!     /// all of it if it exists. Says whether it did exist.
//!     fn save(&self, name: &WorkflowName, files: Vec<(String, Vec<u8>)>)
//!         -> Result<bool, WorkflowStoreError>;
//!     /// Deletes workflow `name` and every file in it. Says whether it existed.
//!     fn forget(&self, name: &WorkflowName) -> Result<bool, WorkflowStoreError>;
//! }
//! ```
//!
//! `adapters::workflows::WorkflowStore::new(dir: PathBuf)` implements it on
//! the folder `dir` (the tests give it a temporary one). File names are plain
//! (no '/', not hidden); `save` refuses others. `save` is all or nothing: it
//! writes the new folder beside the old as a hidden `.<name>.new`, then swaps
//! it in, and the old one's files (a step image the new one lacks) are gone;
//! no hidden entry is left behind. Saves, forgets and reads of one store are
//! serialised (a lock in the store), so `read` and `names` called while a
//! save of the same name runs see the old workflow or the new one, whole:
//! never neither, never a mix of the two. Nothing is ever deleted on a timer:
//! workflows and their images stay until `forget_workflow`.
//!
//! The session reaches the store through one new provided method of
//! `tools::Admit`, which the daemon's `Gate` overrides with the daemon's store:
//!
//! ```ignore
//! /// Where saved workflows are kept; `None`: nowhere.
//! fn workflows(&self) -> Option<&dyn ports::Workflows> { None }
//! ```
//!
//! # Registry changes all three tools use (made here, by #194)
//!
//! - `ToolSpec::description` becomes `Cow<'static, str>`.
//! - `Tool::spec_for(&self, session: &dyn Admit) -> ToolSpec`, provided,
//!   `= self.spec()`. `run_workflow` (#195) overrides it to list the
//!   workflows.
//! - `Registry::list_for(&self, session: &dyn Admit) -> Vec<ToolSpec>`: as
//!   `list()`, through `spec_for`. The daemon's `tools/list` uses it.
//!   `list()` stays, for callers with no session (`spec()` of each tool).
//! - `Effect::Unchecked`: the user's limits don't check the call itself (no
//!   `Action` is asked; read-only mode lets it through), because it gives no
//!   input of its own (`save_workflow`, `forget_workflow`) or each call it
//!   makes is checked on its own (`run_workflow`). `only_reads` is false for
//!   it, so `readOnlyHint` is false. The session's admission (stop,
//!   take-over) still applies, as to every call.
//!
//! # The file format, version 1
//!
//! `workflow.json` is one UTF-8 JSON object (whitespace is the writer's
//! choice). [`expected_document`] builds exactly what saving a set of
//! recorded steps writes.
//!
//! ```json
//! {
//!   "version": 1,
//!   "name": "sign-in",
//!   "description": "Signs in to the example site.",
//!   "inputs": [
//!     {"name": "url_1", "kind": "url"},
//!     {"name": "text_1", "kind": "text"},
//!     {"name": "secret_1", "kind": "secret"}
//!   ],
//!   "steps": [
//!     {"tool": "open_url", "arguments": {"url": {"input": "url_1"}}},
//!     {"tool": "click", "arguments": {"x": 640, "y": 400},
//!      "reference": {"left": 608, "top": 368, "image": "step-2.png"}},
//!     {"tool": "type", "arguments": {"text": {"input": "text_1"}}},
//!     {"tool": "key", "arguments": {"keys": "Tab"}},
//!     {"tool": "type", "arguments": {"text": {"input": "secret_1"}}},
//!     {"tool": "key", "arguments": {"keys": "Return"}}
//!   ]
//! }
//! ```
//!
//! - **`version`**: [`FORMAT_VERSION`]. A reader refuses a file whose
//!   `version` is missing or any other number (#195 says how). Members it
//!   doesn't know, at any level, are ignored.
//! - **`steps`**, in order, numbered 1, 2, … in the workflow (not the
//!   session's numbers). Each is a recorded step: `tool`, `arguments` as
//!   recorded but without `screenshot` (never saved), and `reference` only
//!   if the step has one: the window's `left` and `top` and the file name of
//!   its image, [`image_file`]`(i)`.
//! - **Images**: `step-<i>.png`, 64×64, 8-bit RGBA, exactly the recorded
//!   `Reference::rgba` (decoding it gives those bytes back). One per step
//!   with a reference, none for the others.
//! - **Inputs**. A step's *slot* is `type`'s `text` or `open_url`'s `url`
//!   ([`SLOTS`]); no other argument ever becomes an input. Nothing typed is
//!   saved by accident: a slot's string is written only if the agent lists
//!   it in `fixed`. In this order, it is:
//!   - *secret*, if it equals an item of `secret`: an input of kind
//!     `"secret"`. The agent's `secret` items are written nowhere either: not
//!     in any file, not in the action log (only their lengths), not in the
//!     answer.
//!   - *fixed*, if it equals an item of `fixed`: kept as it is, a plain
//!     string in `arguments`, the only way a slot's string is written. It
//!     is still kept out of the action log (only its length), as `type`
//!     logs its text.
//!   - otherwise an input of kind `"text"` (a `type`) or `"url"` (an
//!     `open_url`).
//!
//! Every input is required: it holds no value, no default, nothing of
//! the recorded string, and `run_workflow` must be given each one.
//! An input's slot holds `{"input": "<input name>"}` in place of the
//! string. Slots of one kind with equal strings share one input. Names are
//! `<kind>_<k>`, counted per kind from 1 in order of first use; `inputs`
//! lists each once, in order of first use. "Equal" is exact: the whole
//! string, case and all.
//!
//! # `save_workflow`
//!
//! Arguments (`additionalProperties` false):
//!
//! | name | type | |
//! |---|---|---|
//! | `name` | string | required; a `WorkflowName` |
//! | `description` | string | required; 1 to [`MAX_DESCRIPTION`] characters, no control characters (so one line), not only spaces |
//! | `from_step` | integer ≥ 1 | the first session step saved (`RecordedStep::number`); default 1 |
//! | `fixed` | array of strings | typed texts or URLs to keep literal; default `[]` |
//! | `secret` | array of strings | typed texts or URLs never to write; default `[]` |
//!
//! It saves the session's recorded steps whose `number` ≥ `from_step`, all
//! of them, in order, replacing any workflow of that name. Its effect is
//! `Unchecked`. Its call is logged with each item of `fixed` and of `secret`
//! as its length (`args::characters`, as `type` logs its text; a `fixed` or
//! `secret` that isn't an array, as its own length), every other argument as
//! given, whether the call succeeds or is refused: the log never holds a
//! typed text or URL in plain text. It is never a
//! recorded step. The result (not an error) is [`saved_text`]: e.g.
//!
//! ```text
//! saved workflow "sign-in": 6 steps (session steps 3 to 8)
//! inputs: url_1 (url), text_1 (text), secret_1 (secret)
//! ```
//!
//! `replaced` in place of `saved` if one of that name existed. Each input is
//! its name and its kind ([`describe_inputs`]); with none, the second line
//! is `inputs: none`. The answer holds no slot's string but a fixed one's.
//!
//! Errors, checked in this order. Bad arguments are `CallError::InvalidArguments`
//! (the text after `invalid arguments: ` is given):
//! - a `name` that isn't a string, or isn't valid: [`BAD_NAME`];
//! - `description`: [`BAD_DESCRIPTION`];
//! - `from_step` not an integer ≥ 1: "`from_step` must be a whole number from 1";
//! - `fixed` or `secret` not an array of strings: "`fixed` must be a list of
//!   strings" (or `secret`);
//! - a string in both: [`BOTH_FIXED_AND_SECRET`];
//! - an item of `fixed` or `secret` that equals no slot of the steps saved:
//!   [`unmatched`]`("fixed", i)`, `i` counting the list's items from 1
//!   (never the string itself).
//!
//! Then, as failed calls (`ToolOutput::error`, logged `error`):
//! - no store: [`NO_STORE`];
//! - no recording, or no step with `number` ≥ `from_step`: [`nothing_to_save`];
//! - the store fails: `can't save workflow "<name>": <why>`.
//!
//! A refused save writes nothing and leaves any workflow of that name as it
//! was.

// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

/// The format `workflow.json` is in.
pub const FORMAT_VERSION: u64 = 1;

/// The steps, inputs and description of a workflow, in its folder.
pub const WORKFLOW_FILE: &str = "workflow.json";

/// The mode of every folder of the store, and of every file in it.
pub const DIR_MODE: u32 = 0o700;
pub const FILE_MODE: u32 = 0o600;

/// The longest a workflow's name and its description may be.
pub const MAX_NAME: usize = 64;
pub const MAX_DESCRIPTION: usize = 200;

/// A step's slots: (tool, argument) whose string is an input unless fixed.
pub const SLOTS: [(&str, &str); 2] = [("type", "text"), ("open_url", "url")];

/// The tools `save_workflow`, `run_workflow` and `forget_workflow`.
pub const WORKFLOW_TOOLS: [&str; 3] = ["save_workflow", "run_workflow", "forget_workflow"];

/// `BadName`'s text, after `invalid arguments: `.
pub const BAD_NAME: &str = "a workflow's name is 1 to 64 ASCII letters, digits, '.', '_' and '-', \
                            starting with a letter or a digit";

/// A bad `description`, after `invalid arguments: `.
pub const BAD_DESCRIPTION: &str =
    "`description` must be 1 to 200 characters on one line, saying what the workflow does";

/// A string in both `fixed` and `secret`, after `invalid arguments: `.
pub const BOTH_FIXED_AND_SECRET: &str = "a text can't be both fixed and secret";

/// The daemon has nowhere to keep workflows.
pub const NO_STORE: &str =
    "there is nowhere to keep workflows: neither HOME nor XDG_DATA_HOME is set";

/// Where the workflows are kept, by the rule above.
pub fn workflows_dir(xdg_data_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    let absolute = |dir: Option<&str>| dir.map(PathBuf::from).filter(|d| d.is_absolute());
    let data = match absolute(xdg_data_home) {
        Some(data) => data,
        None => absolute(home)?.join(".local/share"),
    };
    Some(data.join("hypr-computer").join("workflows"))
}

/// Workflow `name`'s folder in `dir`.
pub fn folder(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

/// Whether `name` is a valid workflow name.
pub fn valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Whether `description` is a valid one.
pub fn valid_description(description: &str) -> bool {
    let count = description.chars().count();
    (1..=MAX_DESCRIPTION).contains(&count)
        && !description.chars().any(char::is_control)
        && !description.trim().is_empty()
}

/// The image file of workflow step `i` (from 1).
pub fn image_file(i: usize) -> String {
    format!("step-{i}.png")
}

/// The failed call's text for a workflow that isn't saved (#195, #197).
pub fn no_such_workflow(name: &str) -> String {
    format!("there is no saved workflow \"{name}\"")
}

/// An item of `fixed` or `secret` (`list`) that equals no slot, after
/// `invalid arguments: `.
pub fn unmatched(list: &str, item: usize) -> String {
    format!("item {item} of `{list}` matches no typed text or URL in the steps saved")
}

/// Nothing to save: `recorded` is the first and last numbers the session
/// holds, if any.
pub fn nothing_to_save(from_step: u64, recorded: Option<(u64, u64)>) -> String {
    match recorded {
        None => "this session has no recorded steps to save".to_owned(),
        Some((first, last)) => format!(
            "there are no recorded steps from step {from_step}: this session holds steps \
             {first} to {last}"
        ),
    }
}

/// A workflow's inputs as `save_workflow` and `run_workflow`'s listing show
/// them: each `(name, kind)`, every one required.
pub fn describe_inputs(inputs: &[(&str, &str)]) -> String {
    if inputs.is_empty() {
        return "none".to_owned();
    }
    inputs
        .iter()
        .map(|(name, kind)| format!("{name} ({kind})"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `save_workflow`'s result text.
pub fn saved_text(
    replaced: bool,
    name: &str,
    session_steps: (u64, u64),
    count: usize,
    inputs: &[(&str, &str)],
) -> String {
    let (first, last) = session_steps;
    format!(
        "{} workflow \"{name}\": {count} step{} (session steps {first} to {last})\ninputs: {}",
        if replaced { "replaced" } else { "saved" },
        if count == 1 { "" } else { "s" },
        describe_inputs(inputs),
    )
}

/// One recorded step, as saving sees it.
pub struct Saved<'a> {
    pub tool: &'a str,
    /// The recorded arguments (an object).
    pub arguments: Value,
    /// The reference window's (`left`, `top`), if the step has one.
    pub reference: Option<(u32, u32)>,
}

/// The `workflow.json` that saving `steps` (the ones from `from_step`) under
/// `name` writes, with `fixed` and `secret`.
pub fn expected_document(
    name: &str,
    description: &str,
    steps: &[Saved<'_>],
    fixed: &[&str],
    secret: &[&str],
) -> Value {
    // (kind, string) of each input, in order of first use, and its name.
    let mut inputs: Vec<(&str, String, String)> = Vec::new();
    let mut saved = Vec::new();
    for (i, step) in (1..).zip(steps) {
        let mut arguments: Map<String, Value> =
            step.arguments.as_object().cloned().expect("an object");
        arguments.remove("screenshot");
        for (tool, slot) in SLOTS {
            if step.tool != tool {
                continue;
            }
            let Some(text) = arguments
                .get(slot)
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                continue;
            };
            let kind = if secret.contains(&text.as_str()) {
                "secret"
            } else if fixed.contains(&text.as_str()) {
                continue;
            } else if tool == "type" {
                "text"
            } else {
                "url"
            };
            let input = match inputs.iter().find(|(k, t, _)| *k == kind && *t == text) {
                Some((_, _, input)) => input.clone(),
                None => {
                    let k = inputs.iter().filter(|(k, _, _)| *k == kind).count() + 1;
                    let input = format!("{kind}_{k}");
                    inputs.push((kind, text, input.clone()));
                    input
                }
            };
            arguments.insert(slot.to_owned(), json!({ "input": input }));
        }
        let mut entry = json!({ "tool": step.tool, "arguments": arguments });
        if let Some((left, top)) = step.reference {
            entry["reference"] = json!({ "left": left, "top": top, "image": image_file(i) });
        }
        saved.push(entry);
    }
    let inputs: Vec<Value> = inputs
        .into_iter()
        .map(|(kind, _, name)| json!({ "name": name, "kind": kind }))
        .collect();
    json!({
        "version": FORMAT_VERSION,
        "name": name,
        "description": description,
        "inputs": inputs,
        "steps": saved,
    })
}

/// A document's inputs as [`describe_inputs`] takes them.
pub fn inputs_of(document: &Value) -> Vec<(&str, &str)> {
    document["inputs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|input| {
            (
                input["name"].as_str().unwrap_or_default(),
                input["kind"].as_str().unwrap_or_default(),
            )
        })
        .collect()
}
