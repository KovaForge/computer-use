//! The mismatch check (#196): before a replayed step with a reference
//! image, whether the screen around its target still looks as it did when
//! the step was recorded. Not a tool.
//!
//! The method is the prototype's (`prototype/image-check/RESULTS.md`): the
//! reference's 60×60 centre against the same window now, at the best of the
//! shifts of up to 2 px, a pixel differing if any of R, G, B does, matching
//! when at most 4% of the pixels differ.

use ports::{BoxFuture, Png, Screen};

use crate::recording::{Reference, crop_rgba};
use crate::settle::Settle;

const SIDE: usize = 64;
const CENTRE: usize = 60;
const MARGIN: usize = (SIDE - CENTRE) / 2;
const SHIFT: usize = 2;
const CENTRE_PIXELS: usize = CENTRE * CENTRE;
/// At most 4% of 3,600 centre pixels may differ.
const MOST_DIFFERING: usize = 144;
const RETRY_INTERVALS: u32 = 5;
const BYTES: usize = SIDE * SIDE * 4;
const CANT_CHECK: &str = "the screen around the target can't be checked: ";

/// What the check found.
pub(crate) enum Check {
    Matches,
    /// It doesn't: why, in words for the agent.
    Differs(String),
}

/// How many pixels of the reference's 60×60 centre differ from the crop's,
/// at the best of the 25 shifts of up to 2 px. Both are 64×64 8-bit RGBA,
/// rows top to bottom ([`Reference::rgba`]'s layout, 16,384 bytes). If
/// either is another length: 3,600, all of them.
pub fn differing(reference: &[u8], crop: &[u8]) -> usize {
    if reference.len() != BYTES || crop.len() != BYTES {
        return CENTRE_PIXELS;
    }
    // No shift first: it is the likeliest best, and every later shift stops
    // counting once it can't beat the best so far.
    let mut best = count(reference, crop, SHIFT, SHIFT, usize::MAX);
    for dy in 0..=2 * SHIFT {
        for dx in 0..=2 * SHIFT {
            if best == 0 {
                return 0;
            }
            if (dx, dy) != (SHIFT, SHIFT) {
                best = best.min(count(reference, crop, dx, dy, best));
            }
        }
    }
    best
}

/// Whether the crop looks as the reference did: never for an image of the
/// wrong size; else the same bytes, or at most 144 pixels differing.
pub fn looks_same(reference: &[u8], crop: &[u8]) -> bool {
    reference.len() == BYTES
        && crop.len() == BYTES
        && (reference == crop || differing(reference, crop) <= MOST_DIFFERING)
}

/// The differing pixels with the reference's centre over the crop at
/// (`dx`, `dy`) (each 0 to 4, 2 being no shift), counted until it reaches
/// `stop`.
fn count(reference: &[u8], crop: &[u8], dx: usize, dy: usize, stop: usize) -> usize {
    let row_bytes = CENTRE * 4;
    let mut n = 0;
    for y in MARGIN..MARGIN + CENTRE {
        let from = (y * SIDE + MARGIN) * 4;
        let to = ((y + dy - SHIFT) * SIDE + MARGIN + dx - SHIFT) * 4;
        let (Some(a), Some(b)) = (
            reference.get(from..from + row_bytes),
            crop.get(to..to + row_bytes),
        ) else {
            return n;
        };
        n += a
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.as_chunks::<4>().0)
            .filter(|(p, q)| p[..3] != q[..3])
            .count();
        if n >= stop {
            return n;
        }
    }
    n
}

/// Whether the screen around a step's target still looks as it did when the
/// step was recorded: one look, and on a mismatch a wait of five settle
/// intervals and one look more.
pub(crate) fn check<'a>(
    screen: &'a dyn Screen,
    reference: &'a Reference,
    settle: Settle,
) -> BoxFuture<'a, Check> {
    Box::pin(async move {
        if reference.rgba.len() != BYTES {
            return Check::Differs(format!(
                "the reference image is the wrong size ({} bytes, not {BYTES}: 64×64 RGBA)",
                reference.rgba.len()
            ));
        }
        if let Ok(crop) = look(screen, reference).await
            && looks_same(&reference.rgba, &crop)
        {
            return Check::Matches;
        }
        tokio::time::sleep(settle.interval * RETRY_INTERVALS).await;
        match look(screen, reference).await {
            Ok(crop) if reference.rgba == crop => Check::Matches,
            Ok(crop) => {
                let diff = differing(&reference.rgba, &crop);
                if diff <= MOST_DIFFERING {
                    Check::Matches
                } else {
                    Check::Differs(format!(
                        "the screen around the target doesn't look as it did when the workflow was saved \
                         ({diff} of {CENTRE_PIXELS} pixels differ; at most {MOST_DIFFERING} may)"
                    ))
                }
            }
            Err(why) => Check::Differs(format!("{CANT_CHECK}{why}")),
        }
    })
}

async fn look(screen: &dyn Screen, reference: &Reference) -> Result<Vec<u8>, String> {
    let half = (SIDE / 2) as u32;
    let cx = reference.left.saturating_add(half);
    let cy = reference.top.saturating_add(half);
    match screen.reference_crop(cx, cy, SIDE as u32).await {
        Ok(Some(patch))
            if patch.left == reference.left
                && patch.top == reference.top
                && patch.rgba.len() == BYTES =>
        {
            return Ok(patch.rgba);
        }
        Ok(Some(_) | None) => {}
        Err(e) => return Err(e.to_string()),
    }
    let shot = screen.screenshot().await.map_err(|e| e.to_string())?;
    crop_at(&shot, reference)
}

fn crop_at(shot: &Png, reference: &Reference) -> Result<Vec<u8>, String> {
    crop_rgba(shot, reference.left, reference.top, SIDE as u32)
        .ok_or_else(|| "the screenshot isn't a PNG that can be read".to_owned())
}
