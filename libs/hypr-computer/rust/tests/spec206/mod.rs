//! Helpers for the tests of #206 ("save_workflow: name and describe inputs",
//! part of #192), written from the spec by an independent test agent. The
//! store, the file format and the texts it builds on are spec194's
//! (spec194/mod.rs), `run_workflow` and its listing spec195's
//! (spec195/mod.rs). A test file that includes this one includes spec194
//! too, as `mod spec194;` at its root.
//!
//! # Files each lane owns
//!
//! **#206**: `crates/tools/src/save_workflow.rs`, `crates/tools/src/workflow.rs`,
//! `docs/reference.md`.
//!
//! **Test agent**: `rust/tests/spec206/`,
//! `rust/tests/tests/save_workflow_inputs_spec.rs`,
//! `rust/tests/tests/run_workflow_inputs_spec.rs`, and the schema test of
//! `rust/tests/tests/save_workflow_spec.rs` (its property list gains `inputs`).
//!
//! Everything is tested through the tools' public interface (`Registry`,
//! the fake sessions of spec194/ and spec195/, the store's files), so no new
//! `pub` item is assumed.
//!
//! # `save_workflow` takes `inputs`
//!
//! A new optional argument `inputs`: an array of objects, each with
//! - `text` (string, required): a typed text or URL in the steps saved,
//!   matched exactly as `fixed` and `secret` match;
//! - `name` (string, required): the input's name ([`valid_input_name`]);
//! - `description` (string, optional): what the input holds
//!   ([`valid_input_description`]).
//!
//! The item names every input made from that text. Inputs no item names
//! keep today's names (`text_k`, `url_k`, `secret_k`, numbered as today). A
//! named secret input stays kind `secret`: its value is never written.
//!
//! Errors (all `invalid arguments: ` + the text), checked after
//! `fixed`/`secret` and in item order: [`BAD_INPUTS_SHAPE`],
//! [`bad_input_name`], [`reserved_input_name`], [`bad_input_description`],
//! [`input_unmatched`], [`input_fixed`], [`input_two_kinds`],
//! [`same_text`], [`same_name`].
//!
//! The action log keeps each item's `name` and `description` but only the
//! length of its `text`, as `{"characters": N}`.
//!
//! # The stored document
//!
//! Each input in `workflow.json` may carry `"description"`, after `name`
//! and `kind`; left out when there is none. Loading accepts inputs without
//! it. A `description` that isn't a string of 1 to 120 characters on one
//! line makes the workflow unreadable: [`bad_stored_description`]`(k)`
//! after spec195's `unreadable(name)`.
//!
//! # How inputs are shown
//!
//! [`describe_inputs`]: `name (kind)`, or `name (kind: description)`, joined
//! with `, `; `none` with none. `save_workflow`'s answer and `run_workflow`'s
//! listing both use it.
//!
//! # Schema and description text
//!
//! `save_workflow`'s schema gains an `inputs` property (an array) whose
//! description says what each item gives and that unnamed inputs are called
//! text_1, url_1, …; its tool description gains [`TOOL_SENTENCE`].

// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

/// The longest an input's name and its description may be.
pub const MAX_INPUT_NAME: usize = 32;
pub const MAX_INPUT_DESCRIPTION: usize = 120;

/// `inputs` isn't a list of objects with a string `text` and `name`.
pub const BAD_INPUTS_SHAPE: &str = "`inputs` must be a list of objects, each with a `text`, a \
                                    `name` and maybe a `description`";

/// The sentence `save_workflow`'s tool description gains.
pub const TOOL_SENTENCE: &str = "Name each input with `inputs`, and say what it holds, so that \
                                 another agent can match a task to it.";

pub fn bad_input_name(i: usize) -> String {
    format!(
        "item {i} of `inputs`: `name` must be 1 to 32 lowercase letters, digits and '_', \
         starting with a letter"
    )
}

pub fn reserved_input_name(i: usize) -> String {
    format!(
        "item {i} of `inputs`: `name` can't look like text_1, url_1 or secret_1, the names \
         unnamed inputs get"
    )
}

pub fn bad_input_description(i: usize) -> String {
    format!("item {i} of `inputs`: `description` must be 1 to 120 characters on one line")
}

pub fn input_unmatched(i: usize) -> String {
    format!("item {i} of `inputs` matches no typed text or URL in the steps saved")
}

pub fn input_fixed(i: usize) -> String {
    format!("item {i} of `inputs` is in `fixed`, so it is not an input")
}

pub fn input_two_kinds(i: usize) -> String {
    format!("item {i} of `inputs` is both a typed text and a URL, so one name can't cover it")
}

pub fn same_text(i: usize, j: usize) -> String {
    format!("items {i} and {j} of `inputs` have the same text")
}

pub fn same_name(i: usize, j: usize) -> String {
    format!("items {i} and {j} of `inputs` have the same name")
}

/// Why a stored workflow whose input `k` (from 1) has a bad description
/// can't be read, after spec195's `unreadable(name)`.
pub fn bad_stored_description(k: usize) -> String {
    format!("input {k} has a bad description")
}

/// Whether `name` is a valid input name (before the reserved check).
pub fn valid_input_name(name: &str) -> bool {
    name.len() <= MAX_INPUT_NAME
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Whether `name` looks like a name an unnamed input gets.
pub fn reserved_input_name_rule(name: &str) -> bool {
    ["text_", "url_", "secret_"].iter().any(|kind| {
        name.strip_prefix(kind)
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
    })
}

/// Whether `description` is a valid input description.
pub fn valid_input_description(description: &str) -> bool {
    let count = description.chars().count();
    (1..=MAX_INPUT_DESCRIPTION).contains(&count)
        && !description.chars().any(char::is_control)
        && !description.trim().is_empty()
}

/// One input as it is shown: (name, kind, description).
pub type Shown<'a> = (&'a str, &'a str, Option<&'a str>);

/// A workflow's inputs as `save_workflow`'s answer and `run_workflow`'s
/// listing show them.
pub fn describe_inputs(inputs: &[Shown<'_>]) -> String {
    if inputs.is_empty() {
        return "none".to_owned();
    }
    inputs
        .iter()
        .map(|(name, kind, description)| match description {
            Some(d) => format!(
                "{name} ({kind}: {})",
                serde_json::to_string(d).expect("a string")
            ),
            None => format!("{name} ({kind})"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}
