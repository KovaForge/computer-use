//! Helpers for the tests of #193 ("Workflows 1/7: record each session's steps
//! in memory", part of #192), written from the spec by an independent test
//! agent. The daemon keeps each session's steps in memory: the tool, its full
//! arguments (unredacted, unlike the action log) and, for a click, scroll or
//! drag, a 64×64 reference image around its target. Nothing touches disk;
//! the steps go when the session ends. One feature: no saving, no replay.
//!
//! # The interface these tests assume
//!
//! **Where.** A new file, `rust/crates/tools/src/recording.rs` (listed in
//! `architecture.rs`'s `TOOLS_NOT_A_TOOL`: it isn't a tool), declared in
//! `lib.rs` and re-exported from the crate root:
//!
//! ```ignore
//! pub use recording::{RecordedStep, Recording, Reference};
//! ```
//!
//! **Types** (`tools::…`):
//!
//! ```ignore
//! /// One session's recorded steps, oldest first, in memory only.
//! /// Send + Sync (a Mutex inside): the guard adds to it through `&self`.
//! pub struct Recording { /* private */ }
//!
//! impl Recording {
//!     /// Empty.
//!     pub fn new() -> Self;
//!     /// A copy of the steps kept, oldest first.
//!     pub fn steps(&self) -> Vec<RecordedStep>;
//! }
//! impl Default for Recording { /* = new() */ }
//!
//! #[derive(Clone, Debug, PartialEq)]
//! pub struct RecordedStep {
//!     /// 1 for the session's first recorded step, then 2, 3, …; never
//!     /// reused, so it stays the same when older steps are dropped.
//!     pub number: u64,
//!     /// The tool that ran: "click", "type", … (a batch's step: its `action`).
//!     pub tool: String,
//!     /// The call's arguments exactly as the tool got them, unredacted.
//!     pub arguments: serde_json::Map<String, serde_json::Value>,
//!     /// Around the target, for `click`, `scroll` and `drag`; else `None`.
//!     pub reference: Option<Reference>,
//! }
//!
//! #[derive(Clone, Debug, PartialEq, Eq)]
//! pub struct Reference {
//!     /// The window's top-left corner on the screen, in pixels.
//!     pub left: u32,
//!     pub top: u32,
//!     /// 64 × 64 pixels, 8-bit RGBA, rows top to bottom, each left to
//!     /// right: exactly 64 * 64 * 4 = 16,384 bytes.
//!     pub rgba: Vec<u8>,
//! }
//! ```
//!
//! **How the guard finds it.** One new provided method on `tools::Admit`:
//!
//! ```ignore
//! /// Where this session's steps are recorded; `None`: nowhere.
//! fn recording(&self) -> Option<&Recording> { None }
//! ```
//!
//! The daemon's `Gate` (`daemon/src/owner.rs`) owns one `Recording` and
//! returns it, so the steps live exactly as long as the session's gate and
//! go with it. The tests reach the recording the same way: a fake `Admit`
//! of their own that owns a `Recording`, and a fake `ports::Screen`, driven
//! through `tools::Registry::builtin().call(…)`; afterwards they read
//! `recording.steps()`. (So `workspace-tests` gains `tools` as a
//! dev-dependency in phase B.)
//!
//! **Raw RGBA, not a PNG.** The screen's screenshot is a PNG (RGB or RGBA):
//! the guard decodes it (the `png` crate, as `screen` uses) and keeps the
//! window's raw pixels. Raw bytes are what the mismatch check (#192, PR 4)
//! compares without decoding each time, are what a test can compare exactly
//! with [`reference_window`], and RGBA lets a pixel off a tiny screen be
//! marked as none (alpha 0). Saving (PR 2) encodes them once. 16 KiB a step.
//!
//! # The behaviours the tests pin
//!
//! - **What is recorded.** Every call the guard ran that ended `Outcome::Ok`
//!   (as the action log says it) of the tools in [`RECORDED_TOOLS`]: one
//!   step per call, added when the call ends. Calls of `screenshot` (it only
//!   looks: nothing to replay) are never recorded, including the screenshot
//!   a `screenshot: true` (or `batch`'s and `open_url`'s default) adds after
//!   an action. `batch` itself is not a step; its steps are (below).
//! - **What isn't.** A call that ended `error` (the tool failed, the session
//!   or the user's limits refused it, read-only), `stopped` (refused or ended
//!   by the user's stop, or taken over and stopped) or `invalid` (unknown
//!   tool, bad arguments) adds nothing: the recording is as it was.
//! - **Order.** Steps are in the order their calls ended, which, as a
//!   session's calls run one at a time, is the order they were made.
//! - **Batch.** Each of a batch's steps that ran and worked is a step of its
//!   own, where the batch was in the order: tool = the step's `action`,
//!   arguments = the step's object without `action`. A batch whose step `n`
//!   fails records steps `1..n` (they did happen on the screen), not `n`,
//!   and none after it. A batch refused as a whole (bad arguments in any
//!   step, a bad `screenshot`, a refused admission) records nothing.
//! - **Arguments in full.** Exactly the map the tool was given: for a call
//!   of the agent's own, what it sent, `screenshot` included if it sent it
//!   (an absent one stays absent; nothing is filled in by defaults); typed
//!   text, keys and URLs as they are, never their length as in the log.
//! - **The reference image.** For `click` around (`x`, `y`), for `scroll`
//!   around (`x`, `y`), for `drag` around where it presses, (`x1`, `y1`).
//!   It is cut from a screenshot of the session's screen taken after the
//!   guard let the call through (admission and limits) and *before* the tool
//!   acts, so it shows what the target looked like when the step began; for
//!   a batch's step, just before that step. That screenshot is the guard's
//!   own: it is not a call, not in the action log (which gains no record
//!   and no picture from it), never in the agent's answer. If it can't be
//!   taken or decoded, the step is still recorded, with `reference: None`.
//!   Every other recorded tool's step has `reference: None`.
//! - **The window at the edges.** 64×64, centred on the target: `left =
//!   x - 32`, `top = y - 32`, so the target is pixel (32, 32) of the window.
//!   Near an edge the window is moved, not cut, to stay on the screen:
//!   `left = min(max(x - 32, 0), width - 64)` and likewise `top` with
//!   `height`; the image is always 64×64 real pixels and `left`/`top` say
//!   where it is. (Only a screen narrower or shorter than 64 pixels, which
//!   sessions don't have, leaves some of it off the screen: those pixels are
//!   0, 0, 0, 0 and `left`/`top` are 0.) [`reference_window`] is the rule.
//! - **Memory bound.** At most [`MAX_RECORDED`] steps a session: adding one
//!   more drops the oldest. Numbers keep counting: after 1,001 steps the
//!   recording holds numbers 2 to 1,001. (At 16 KiB an image, 16 MiB at
//!   most per session.)
//! - **The session ends.** The steps are dropped with the session's `Gate`;
//!   nothing else holds them.
//! - **Nothing on disk.** Recording writes no file, anywhere. The daemon
//!   test runs a real session (types a text no log would keep, clicks,
//!   scrolls, drags, a batch) and finds no file under the test's home, its
//!   XDG dirs or the runtime dir that wasn't there before except the action
//!   log's own, no file anywhere in them holding the typed text, and no
//!   `workflows` dir.
//! - **Unchanged.** Every tool's answer, and the action log (its records,
//!   their redacted arguments and its pictures), are exactly as before.

// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

pub mod fake;

/// The width and height of a reference image, in pixels.
pub const SIDE: u32 = 64;

/// The most steps a session's recording keeps.
pub const MAX_RECORDED: usize = 1000;

/// The tools whose calls that worked are recorded.
pub const RECORDED_TOOLS: [&str; 8] = [
    "launch_app",
    "click",
    "move",
    "type",
    "key",
    "scroll",
    "drag",
    "open_url",
];

/// The recorded tools whose steps have a reference image.
pub const TARGETED: [&str; 3] = ["click", "scroll", "drag"];

/// The reference window for a target at (`x`, `y`) on a screen `width` ×
/// `height` whose pixels are `rgba` (8-bit RGBA, rows top to bottom): its
/// top-left corner and its 64×64 RGBA pixels, by the rule above.
pub fn reference_window(
    width: u32,
    height: u32,
    rgba: &[u8],
    x: u32,
    y: u32,
) -> ((u32, u32), Vec<u8>) {
    assert_eq!(
        rgba.len(),
        (width * height * 4) as usize,
        "a {width}×{height} RGBA screen"
    );
    let start = |at: u32, size: u32| at.saturating_sub(SIDE / 2).min(size.saturating_sub(SIDE));
    let (left, top) = (start(x, width), start(y, height));
    let mut window = Vec::with_capacity((SIDE * SIDE * 4) as usize);
    for row in top..top + SIDE {
        for col in left..left + SIDE {
            if row < height && col < width {
                let i = ((row * width + col) * 4) as usize;
                window.extend_from_slice(&rgba[i..i + 4]);
            } else {
                window.extend_from_slice(&[0; 4]);
            }
        }
    }
    ((left, top), window)
}
