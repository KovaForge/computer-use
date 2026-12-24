//! Helpers for the black-box tests of #138 ("Rust tool: batch several
//! actions in one call"), written from the spec (the issue, v0.8's `batch`
//! in `server.py`, and the guard in `rust/crates/tools/src/registry.rs`) by
//! an independent test agent.
//!
//! They drive the real daemon, shim and screen as agents do (MCP through the
//! shim), and the `hypr-computer` command as the user runs it, each test in a
//! throwaway home and runtime dir under /tmp with a cleared environment.
//! Agents, their probes, stopping and the action log come from #28's and
//! #34's helpers (`spec28/`, `spec34/`); take-over tests use #30's
//! (`spec30/`). What a batch's reply says is read by `result.rs`, which
//! needs nothing else, so any test can use it.
//!
//! # The interface these tests assume
//!
//! **The tool.** `batch` runs several input actions in one call, in order,
//! and stops at the first one that fails. `tools/list` lists it after every
//! other tool, with `readOnlyHint: false`.
//!
//! **Arguments.**
//!
//! ```json
//! {"steps": [{"action": "click", "x": 640, "y": 400},
//!            {"action": "type", "text": "Ada Lovelace"},
//!            {"action": "key", "keys": "Tab"}],
//!  "screenshot": true}
//! ```
//!
//! - `steps` (required): a list of 1 to [`MAX_STEPS`] (50) steps.
//! - A step is an object: `action` names one of the input tools, `click`,
//!   `move`, `type`, `key`, `scroll` or `drag` ([`ACTIONS`]); its other
//!   members are that tool's own arguments, with the same names, types,
//!   defaults and limits as in a call of the tool on its own.
//! - `screenshot`, `launch_app`, `open_url` and `batch` are not steps.
//!   `launch_app` and `open_url` wait for windows and pages, and an agent
//!   should look before acting on what they open; a screenshot mid-batch
//!   would be seen only after the batch anyway. For a look at the end there
//!   is `screenshot`:
//! - `screenshot` (optional boolean, default `false`): once every step has
//!   worked, the reply ends with a screenshot, as the `screenshot` tool
//!   gives it (an image block, PNG), of the screen after the last step.
//! - The input schema in `tools/list` says so: `steps` is a required
//!   `array` whose `items` are objects with an `action` property whose
//!   `enum` is exactly [`ACTIONS`].
//!
//! **Refusals first.** A batch is a tool call like any other: the guard
//! refuses it as a whole, before looking at its steps, when the agent is
//! stopped ("Stopped by the user", ask the user), when its screen is still
//! starting, or when the user's limits refuse input now (read-only, or an
//! app limit and no allowed app in front). So a stopped agent's batch, or
//! one in read-only mode, is refused even if its steps are bad.
//!
//! **Bad steps, before anything runs.** Then the whole batch is checked
//! before any step runs. Any of these makes it fail as bad arguments, the
//! way a tool's bad arguments fail today (a JSON-RPC invalid-params error;
//! a failed tool result would do too), with nothing reaching the screen:
//! - `steps` missing, not a list, empty, or longer than 50 (the message
//!   says `steps`, and `50` when it is too long);
//! - a step that isn't an object, has no `action`, or whose `action` isn't
//!   one of [`ACTIONS`] (a tool that isn't an input tool included);
//! - a step argument its tool would refuse by itself, whatever the screen:
//!   missing, of the wrong type, out of range or not one of the choices
//!   (`click` without `y`, `x: "ten"`, `count: 4`, `button: "side"`,
//!   `scroll`'s `direction: "sideways"`, `type` text with a control
//!   character other than `\n` and `\t`);
//! - `screenshot` that isn't a boolean.
//!
//! The message names the first bad step as `step N`, counting from 1, and
//! its argument or action at fault. What only the screen can tell, such as
//! a point off the screen (`x: 1280` on a 1280-pixel-wide screen), is found
//! when that step runs, and fails it there.
//!
//! **Running.** The steps run in order, one at a time, each exactly as the
//! same call made on its own would run, through the same guard (`Registry::
//! call`'s checks), so every step is checked as it comes:
//! - stop: once the user stops the agent, no further step runs; a step in
//!   progress ends as a stopped call does, its buttons and keys released;
//! - take-over: a step waits while the user has the screen, and runs once
//!   it is handed back; a step already giving input when the user clicks
//!   in finishes first. A batch called during a take-over waits before its
//!   first step;
//! - limits: the user's limits as they are when the step starts (read-only,
//!   allowed apps against the app in front then, a password manager in
//!   front). `hypr-computer allow` during a batch applies from its next
//!   step on; the step in progress finishes.
//!
//! **The reply.** One line per step that ran or was refused, in order,
//! `Step N (ACTION): TEXT`, where `N` counts from 1 and `TEXT` is what that
//! call alone would have said (`Step 1 (click): Clicked at (640, 400).`).
//! - Every step worked: not an error (`isError` false). With `screenshot:
//!   true`, an image block follows the text.
//! - A step failed (its tool failed, a limit refused it, the user stopped
//!   it): the reply is a failed tool call (`isError: true`, never a
//!   protocol error, since earlier steps did happen). The failing step's
//!   line has its failure text, such as the read-only refusal (which says
//!   to ask the user) or "Stopped by the user" (and to ask the user); no
//!   line follows for any later step, and none of them runs. The text also
//!   says the steps after it weren't run (in words of the implementation's
//!   choosing). No screenshot is taken.
//! - If the user took over the screen during the batch, the reply says the
//!   user "took over", once, as a single call's does.
//!
//! **The action log** (#34). Each step that ran or was refused gets a
//! record of its own, exactly as the same call made on its own would: its
//! `tool` is the step's action, its `arguments` the step's other members as
//! that tool records them (`type`'s `text` as `{"characters": N}`; a `key`
//! that types a character as `{"characters": 1}`), its `result` `ok`,
//! `error` or `stopped`. A step that never ran has no record. The final
//! screenshot, if any, gets a `screenshot` record. The batch call itself
//! gets exactly one record too, `tool: "batch"`, whose `result` is the
//! batch's (`ok`; `error`; `stopped`; `invalid` for bad steps, with no step
//! records) and whose `arguments` are `{"steps": [...]}` (plus
//! `screenshot` if given), each valid step there as `{"action": ...}` plus
//! its arguments as its own record has them. Where the `batch` record
//! falls among its steps' records is the implementation's choice; the
//! steps' records are in step order. Nothing typed reaches the disk.

// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

#[path = "../spec34/mod.rs"]
pub mod spec34;

pub mod result;

#[allow(unused_imports)]
pub use result::{ACTIONS, MAX_STEPS};
#[allow(unused_imports)]
pub use spec34::{Record, World, assert_nowhere, assert_stopped, probe, wait_until};

use serde_json::Value;

/// The records of session `n` (from index `start` on) that aren't the
/// `batch` calls' own: the steps', and any other call's.
pub fn step_records(world: &World, n: u64, start: usize) -> Vec<Record> {
    world.session_records(n)[start..]
        .iter()
        .filter(|r| r.tool() != "batch")
        .cloned()
        .collect()
}

/// The `batch` records of session `n` from index `start` on.
pub fn batch_records(world: &World, n: u64, start: usize) -> Vec<Record> {
    world.session_records(n)[start..]
        .iter()
        .filter(|r| r.tool() == "batch")
        .cloned()
        .collect()
}

/// (tool, arguments, result) of each record, for comparing.
pub fn short(records: &[Record]) -> Vec<(String, Value, String)> {
    records
        .iter()
        .map(|r| {
            (
                r.tool().to_owned(),
                r.arguments().clone(),
                r.result().to_owned(),
            )
        })
        .collect()
}
