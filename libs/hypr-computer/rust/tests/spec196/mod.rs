//! Helpers for the tests of #196 ("Workflows 4/7: stop when the screen
//! doesn't match", part of #192), written from the spec by an independent
//! test agent. It fills in the mismatch hook spec195 left as "it matches".
//! The method is the one the prototype on `prototype/image-check` chose
//! (its `RESULTS.md`); this file pins it.
//!
//! # Files the implementer owns
//!
//! - `crates/tools/src/mismatch.rs`: the comparison and the check.
//! - `crates/tools/src/lib.rs`: one line, `pub use mismatch::{differing,
//!   looks_same};`. Nothing else.
//! - `crates/tools/src/run_workflow.rs`: only where calling the check needs
//!   it (spec195 already calls it before each step with a reference and
//!   stops on `Differs`). Nothing else.
//!
//! **Test agent**: `rust/tests/spec196/`, `rust/tests/tests/mismatch_spec.rs`,
//! `rust/tests/tests/run_workflow_mismatch_spec.rs`, and the spec195 tests
//! and fake that assumed #195's always-matching check (their references now
//! show what the fake screen shows).
//!
//! # The comparison
//!
//! ```ignore
//! // tools (mismatch.rs), re-exported from the crate root
//!
//! /// How many pixels of the reference's 60×60 centre differ from the
//! /// crop's, at the best of the 25 shifts of up to 2 px. Both are 64×64
//! /// 8-bit RGBA, rows top to bottom (`Reference::rgba`'s layout,
//! /// 16,384 bytes). If either is another length: 3,600, all of them (it
//! /// never panics).
//! pub fn differing(reference: &[u8], crop: &[u8]) -> usize;
//!
//! /// `reference == crop` (bytes), or else `differing(..) <= 144`.
//! pub fn looks_same(reference: &[u8], crop: &[u8]) -> bool;
//! ```
//!
//! [`differing`](fn@differing) is the rule, exactly:
//! - The reference's centre is its pixels `(x, y)` for `x, y` in
//!   `2..62` ([`MARGIN`], [`CENTRE`]): 3,600 pixels.
//! - For each shift `dx, dy` in `-2..=2` ([`SHIFT`]), reference pixel
//!   `(x, y)` is compared with crop pixel `(x + dx, y + dy)`, which is always
//!   inside the crop. Only the reference's centre is shifted over; the
//!   reference is never moved.
//! - Two pixels differ if any of R, G, B differs at all. Alpha is ignored.
//! - The result is the lowest count over the 25 shifts.
//! - Either image not exactly 16,384 bytes: [`CENTRE_PIXELS`], so it never
//!   matches (`looks_same` is false even if the two are equal bytes). No
//!   panic: non-test code may not panic (AGENTS.md).
//!
//! [`looks_same`](fn@looks_same) is false for an image of the wrong size;
//! else it checks byte equality first (the fast path), then matches when at most [`MOST_DIFFERING`] pixels differ (4%).
//!
//! # The check
//!
//! The signature is spec195's, unchanged:
//!
//! ```ignore
//! // tools (mismatch.rs), private to the crate
//! pub(crate) enum Check { Matches, Differs(String) }
//! pub(crate) fn check<'a>(
//!     screen: &'a dyn Screen,
//!     reference: &'a Reference,
//!     settle: Settle,
//! ) -> BoxFuture<'a, Check>;
//! ```
//!
//! 0. If `reference.rgba` isn't 16,384 bytes: `Differs(`[`wrong_size`]`(len))`
//!    at once, with no look and no wait (the store's loader refuses such an
//!    image, so a replay never meets one; the check still doesn't panic).
//! 1. **Look**: one `screen.screenshot()` (the replay's own: not a call, not
//!    in the action log, not recorded, never in the answer). Decode it (RGB
//!    or RGBA PNG) and cut the 64×64 window at the reference's `left`, `top`
//!    as RGBA; a pixel off the screen is `0, 0, 0, 0` (#193's rule). If
//!    [`looks_same`](fn@looks_same)`(reference.rgba, window)`: `Matches`,
//!    after that one look.
//! 2. Else **wait** [`retry_wait`]`(settle)` (`settle.interval` × 5: 500 ms
//!    with `Settle::REPLAY`), then **look once more** the same way. If it
//!    looks the same now: `Matches`.
//! 3. Else `Differs(`[`differs`]`(n))`, `n` being [`differing`](fn@differing)
//!    on the second look. No third look.
//!
//! A look that fails (no screenshot, or not a PNG) counts as a mismatch on
//! that look; if the second one fails, the text is [`CANT_CHECK`] then the
//! error's own words.
//!
//! So a step whose area matches costs one look and no wait; a mismatch
//! costs exactly two looks with the wait between them. After `Differs` the
//! step doesn't run (no admission, no action, no log record, not recorded)
//! and `run_workflow` ends as spec195 says for a failed step: first text
//! `stopped_at(name, i, N, tool, why)` with `why` = [`differs`]`(n)`, then
//! a screenshot through the guard (in the log as `screenshot`), and the
//! log's last record `run_workflow`, an error. The steps before it ran;
//! none after it do.

// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

use std::time::Duration;

/// A reference image's side.
pub const SIDE: usize = 64;
/// The side of the centre compared.
pub const CENTRE: usize = 60;
/// Where the centre starts, in x and in y: `(SIDE - CENTRE) / 2`.
pub const MARGIN: usize = 2;
/// The largest shift tried, in x and in y.
pub const SHIFT: usize = 2;
/// Pixels in the centre.
pub const CENTRE_PIXELS: usize = CENTRE * CENTRE;
/// The most differing pixels that still match: 4% of 3,600.
pub const MOST_DIFFERING: usize = 144;
/// The wait before the one retry, in settle intervals.
pub const RETRY_INTERVALS: u32 = 5;

/// The wait between the check's two looks.
pub fn retry_wait(interval: Duration) -> Duration {
    interval * RETRY_INTERVALS
}

/// The start of `why` when the second look can't be taken or decoded.
pub const CANT_CHECK: &str = "the screen around the target can't be checked: ";

/// `why` when the area around the target still differs after the retry.
pub fn differs(differing: usize) -> String {
    format!(
        "the screen around the target doesn't look as it did when the workflow was saved \
         ({differing} of {CENTRE_PIXELS} pixels differ; at most {MOST_DIFFERING} may)"
    )
}

/// `why` when the reference image is the wrong size: `len` bytes.
pub fn wrong_size(len: usize) -> String {
    format!(
        "the reference image is the wrong size ({len} bytes, not {}: 64×64 RGBA)",
        SIDE * SIDE * 4
    )
}

/// The rule, as the tests compute it: both 64×64 RGBA, or else all of them.
pub fn differing(reference: &[u8], crop: &[u8]) -> usize {
    if reference.len() != SIDE * SIDE * 4 || crop.len() != SIDE * SIDE * 4 {
        return CENTRE_PIXELS;
    }
    let rgb = |image: &[u8], x: usize, y: usize| {
        let at = (y * SIDE + x) * 4;
        [image[at], image[at + 1], image[at + 2]]
    };
    let mut best = usize::MAX;
    for dy in 0..=2 * SHIFT {
        for dx in 0..=2 * SHIFT {
            let mut count = 0;
            for y in MARGIN..MARGIN + CENTRE {
                for x in MARGIN..MARGIN + CENTRE {
                    let (cx, cy) = (x + dx - SHIFT, y + dy - SHIFT);
                    if rgb(reference, x, y) != rgb(crop, cx, cy) {
                        count += 1;
                    }
                }
            }
            best = best.min(count);
        }
    }
    best
}

/// 64×64 RGBA, every pixel `rgb` with alpha 255.
pub fn plain(rgb: [u8; 3]) -> Vec<u8> {
    [rgb[0], rgb[1], rgb[2], 255].repeat(SIDE * SIDE)
}

/// A textured `width`×`height` RGBA image from `seed`: no two shifts of it
/// look alike.
pub fn noise(seed: u64, width: usize, height: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..width * height)
        .flat_map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let [r, g, b, ..] = state.to_le_bytes();
            [r, g, b, 255]
        })
        .collect()
}

/// The 64×64 window of a `width`-wide RGBA image at `left`, `top`.
pub fn window(image: &[u8], width: usize, left: usize, top: usize) -> Vec<u8> {
    (top..top + SIDE)
        .flat_map(|y| image[(y * width + left) * 4..][..SIDE * 4].to_vec())
        .collect()
}

/// A 64×64 RGBA image as a PNG.
pub fn rgba_png(rgba: &[u8]) -> Vec<u8> {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, SIDE as u32, SIDE as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(rgba).unwrap();
    writer.finish().unwrap();
    png
}

/// A PNG's pixels as RGBA.
pub fn decode(png: &[u8]) -> Vec<u8> {
    let decoder = png::Decoder::new(png);
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        other => panic!("an RGB or RGBA PNG, not {other:?}"),
    }
}

/// The class of a pair from the prototype's corpus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The same screen again (caret, redraw, reload, timing).
    Same,
    /// The page moved 1 px, or the crop was taken 1 px off.
    Shift,
    /// The element moved, or other text or another page.
    Different,
    /// Content not drawn yet, skeletons, spinners.
    Loading,
}

/// Pairs copied from `prototype/image-check/corpus` into `spec196/corpus/`
/// (`<app>-<id>-{ref,cand}.png`): app, id, class, and the prototype's
/// differing count for it (best of ±2 px, threshold 0).
pub const CORPUS: &[(&str, &str, Class, usize)] = &[
    ("web", "same-001", Class::Same, 17),
    ("term", "same-002", Class::Same, 90),
    ("web", "minor-053", Class::Shift, 0),
    ("term", "minor-033", Class::Shift, 0),
    ("term", "different-029", Class::Different, 186),
    ("web", "different-024", Class::Different, 797),
    ("term", "loading-004", Class::Loading, 397),
    ("web", "loading-036", Class::Loading, 1720),
];

/// A corpus pair's reference and candidate, as RGBA.
pub fn corpus_pair(app: &str, id: &str) -> (Vec<u8>, Vec<u8>) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("spec196/corpus");
    let read = |side: &str| {
        let path = dir.join(format!("{app}-{id}-{side}.png"));
        decode(&std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
    };
    (read("ref"), read("cand"))
}
