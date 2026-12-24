//! Helpers for the tests of #197 ("Workflows 5/7: forget_workflow", part of
//! #192), written from the spec by an independent test agent. The store,
//! workflow names and the shared texts are spec194's (spec194/mod.rs); a test
//! file that includes this one includes that one too, as `mod spec194;` at
//! its root.
//!
//! # Files each lane owns
//!
//! **#197 (this one)**, which calls the store (`ports::Workflows::forget`)
//! and never changes it:
//! - `crates/tools/src/forget_workflow.rs` (new): the tool.
//! - `crates/tools/src/lib.rs`: its `mod` line.
//! - `crates/tools/src/registry.rs`: its line in `TOOLS`. Nothing else.
//!
//! **Test agent**: `rust/tests/spec197/` and
//! `rust/tests/tests/forget_workflow_spec.rs`.
//!
//! # `forget_workflow`
//!
//! Arguments (`additionalProperties` false): `name`, a string, required.
//!
//! Its effect is `Unchecked` (spec194): no limit checks it and read-only
//! mode lets it through; the session's admission (stop, take-over) applies.
//! Its call is logged with `name` as given. It is never a recorded step.
//!
//! Once the session admits the call, in this order:
//! 1. `name` not a string or not a valid name: `CallError::InvalidArguments`
//!    with spec194's `BAD_NAME`.
//! 2. No store: failed call (`ToolOutput::error`) with spec194's `NO_STORE`.
//! 3. No workflow of that name (no real folder of that name: a link, a file
//!    or a hidden entry isn't one, and is left as it is): failed call with
//!    spec194's `no_such_workflow(name)`.
//! 4. The store fails: failed call, `can't forget workflow "<name>": <why>`.
//! 5. Otherwise: [`forgot`]`(name)`, not an error.
//!
//! **What goes.** The workflow's whole folder: `workflow.json`, every
//! `step-<i>.png` reference image, and any other file in it. Nothing else
//! in the store changes: other workflows and their images stay. A workflow
//! that can't be read (spec195: bad JSON, another `version`) is forgotten
//! all the same. Forgetting is final: the name is free to save again, and
//! `run_workflow` then says `no_such_workflow` for it, and its listing
//! (spec195) leaves it out from the next `tools/list` on.
//!
//! No other code deletes workflows or their images: they never expire, as
//! the action log does.

// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

/// A fake session with a store on disk (or none), and its action log.
pub mod fake;

/// `forget_workflow`'s result text.
pub fn forgot(name: &str) -> String {
    format!("forgot workflow \"{name}\" and its reference images")
}
