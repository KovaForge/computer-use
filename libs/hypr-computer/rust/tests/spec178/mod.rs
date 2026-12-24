//! Helpers for the black-box tests of #178 ("close the turns gap with v0.8:
//! a screenshot after an action, a batch that agents actually use"), written
//! from the spec (the issue, `batch`'s `screenshot` in
//! `rust/crates/tools/src/batch.rs`) by an independent test agent. Two
//! tickets: 178-1 (the `screenshot` argument) and 178-2 (the descriptions).
//! The follow-up (the form task still took far more turns than v0.8's)
//! adds three: 178-3 (the server's instructions), 178-4 (`open_url` and
//! `batch` show the screen by default) and 178-5 (a `screenshot` that isn't
//! a boolean is an error on every tool that takes it).
//!
//! # The interface these tests assume
//!
//! **178-1: `screenshot` on the input tools.** `click`, `move`, `type`,
//! `key`, `scroll`, `drag` and `open_url` ([`SHOT_TOOLS`]) each take one
//! more optional argument, named `screenshot`, a boolean, default `false`
//! (the same name, type and meaning as `batch`'s).
//!
//! - **Schema.** In `tools/list`, each of those tools' `inputSchema.properties`
//!   has `screenshot` with `"type": "boolean"` and `"default": false`, and a
//!   non-empty `description`. It is not in `required`. `batch`'s schema is
//!   unchanged (its `screenshot` stays; a step's `action` enum stays the six
//!   input tools, without `open_url`). Tools that don't act (`screenshot`,
//!   `launch_app`) gain nothing.
//! - **Result.** With `screenshot: true` and the action working, the result
//!   is what the action alone gives (the same text content, first), then one
//!   more content block: an `image` block, PNG (`mimeType: "image/png"`),
//!   the same block the `screenshot` tool returns, of the agent's screen
//!   taken after the action finished. Not an error. `screenshot: false`,
//!   `null` or absent: the result is exactly as before, no image block.
//! - **Failure.** If the action itself fails (bad arguments, a point off the
//!   screen, a failed page load), or the guard or the user's limits refuse
//!   the call (stopped by the user, read-only, allowed apps), the result is
//!   that error alone, as without `screenshot`: no image block, and no
//!   screenshot is taken.
//! - **Bad value.** `screenshot` that isn't a boolean (a string, a number)
//!   fails as bad arguments, as it does for `batch`; the message names
//!   `screenshot`; nothing reaches the screen.
//! - **Steps of a batch** don't take it: a step with `screenshot: true` is
//!   bad arguments naming `screenshot`, since the batch's own `screenshot`
//!   is the one look at the end.
//! - **Log.** The action's record is as without it (`screenshot: true`
//!   isn't a secret: it may appear in `arguments` as `true`), and the
//!   trailing screenshot gets a `screenshot` record of its own, as a
//!   batch's does.
//!
//! **178-2: descriptions.** The tool descriptions in `tools/list` say:
//! - `batch`: that it is for forms and for several steps of input (the
//!   words "form" and "step" each appear), that it saves turns, and that it
//!   takes `screenshot`;
//! - each of the seven tools of [`SHOT_TOOLS`]: that it takes the
//!   `screenshot` option (the word `screenshot` appears), and, for the six
//!   that a batch can run, that `batch` is the choice for several in a row
//!   (the word `batch` appears).
//!
//! Only these facts are tested, not the wording.
//!
//! **178-3: the server's instructions.** v0.8's server told the agent how to
//! use it, in the MCP `instructions` of its server info, and agents followed
//! it by batching; the Rust server (`SessionServer::get_info`) sends none.
//! Now it does.
//!
//! - **Where.** The same `instructions` string, a non-empty one, in the
//!   `result` of both ways a client opens a session, over the shim like any
//!   request: `initialize` (MCP 2025-06-18 and earlier: the handshake), and
//!   `server/discover` (MCP 2026-07-28, the one Claude Code 2.1 speaks: it
//!   sends no `initialize`, and every request carries `_meta` with
//!   `io.modelcontextprotocol/protocolVersion` and `.../clientCapabilities`).
//!   A discover needs no `initialize` before it and no ready screen.
//! - **What it says.** Facts only, found by [`instruction_gaps`]: compared
//!   in lower case with backticks, quotes and white space left out, it
//!   contains: "as few calls as possible" (or "fewest calls"); "pixel" and
//!   "screenshot" (coordinates are pixels in the latest screenshot);
//!   `screenshot:true` (pass it on an action instead of a separate
//!   screenshot call); and "batch" with "click", "type" and "return" (send
//!   several known next actions, such as click a field, type, press Return,
//!   in one `batch`). It is at most [`MAX_INSTRUCTIONS`] characters: a
//!   short note, not a manual. The wording is the implementation's.
//! - **Not changed.** `serverInfo`'s name and version, the `tools`
//!   capability and `tools/list` are as before.
//!
//! **178-4: `open_url` and `batch` show the screen by default.** v0.8
//! returned a screenshot from both without being asked; the Rust ones don't.
//! Now the `screenshot` argument of `open_url` and of `batch` defaults to
//! `true`:
//!
//! - **Schema.** In `tools/list`, their `screenshot` property has
//!   `"type": "boolean"` and `"default": true`, and a description that says
//!   it is on by default and how to turn it off. The other tools that take
//!   it (`click`, `move`, `type`, `key`, `scroll`, `drag`) keep `"default":
//!   false`, and a step of a batch still can't have it.
//! - **Result.** `screenshot` absent or `null`: as if `true`, so a call that
//!   works ends with one PNG image block, taken after it (`open_url`: once
//!   the page has loaded; `batch`: after the last step). `false`: no image,
//!   exactly as before. The failure rules of 178-1 stand: a failed or
//!   refused call has no image, and no screenshot is taken.
//! - **Log.** An absent `screenshot` isn't logged as an argument (the log
//!   keeps what the agent sent), but the screenshot taken because of the
//!   default gets its own `screenshot` record, as a requested one does.
//! - **The tests' own batches.** The helper `spec138::result::batch` now
//!   says `"screenshot": false`, so the older tests of what a batch does
//!   still see just that; the ones that look at the image say `true` or
//!   leave it out on purpose.
//!
//! **178-5: a `screenshot` that isn't a boolean.** On every tool that takes
//! it (the seven of [`SHOT_TOOLS`] and `batch`), any value but `true`,
//! `false` or `null` (a string such as `"true"`, `"false"`, `"yes"` or `""`,
//! a number, a list, an object) fails the call as bad arguments, and so is
//! never silently read as "no image", nor as "image": the message names
//! `screenshot`, the result has no image, nothing reaches the screen (no
//! step of a batch runs, no page is opened), and the log has one record,
//! `invalid`, for the call, and no `screenshot` record.

// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

/// The most characters the server's instructions may have.
pub const MAX_INSTRUCTIONS: usize = 3000;

/// What of 178-3's facts the instructions `text` leaves out; empty if none.
pub fn instruction_gaps(text: &str) -> Vec<&'static str> {
    let flat: String = text
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '`' | '"' | '\'' | '*'))
        .collect();
    let has = |word: &str| flat.contains(word);
    let mut gaps = Vec::new();
    if text.trim().is_empty() {
        return vec!["any text at all"];
    }
    if text.chars().count() > MAX_INSTRUCTIONS {
        gaps.push("brevity (at most 3000 characters)");
    }
    if !(has("asfewcallsaspossible") || has("fewestcalls")) {
        gaps.push("\"as few calls as possible\"");
    }
    if !(has("pixel") && has("screenshot")) {
        gaps.push("coordinates are pixels in the latest screenshot");
    }
    if !has("screenshot:true") {
        gaps.push("`screenshot: true` on an action instead of a separate screenshot call");
    }
    if !(has("batch") && has("click") && has("type") && has("return")) {
        gaps.push("several known next actions (click, type, Return) in one `batch`");
    }
    gaps
}

/// The tools that take `screenshot`.
pub const SHOT_TOOLS: [&str; 7] = ["click", "move", "type", "key", "scroll", "drag", "open_url"];
