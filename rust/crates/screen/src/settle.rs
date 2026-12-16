//! Giving the app on the screen time for the agent's input. Long text goes in
//! parts, each once the app has read the last: all at once, it would fill
//! the app's connection faster than the app reads it, and the screen would
//! drop the app. A drag goes in parts too. After the input, the wait goes on until the screen shows the
//! app's response, so the agent's next screenshot has it: the app has read
//! the input, and then kept still for a moment, or drew nothing in response.
//! A browser that is still loading the page the input sent it to keeps still
//! too: `navigation` waits for that load.

use std::time::{Duration, Instant};

use ports::{Action, InputGate, Point, ScreenError};

use crate::off_screen;
use crate::process::{Pipe, ScreenChild};
use crate::protocol::Request;

/// The longest wait for the app to read the input, for an app that hangs.
const READ_LIMIT: Duration = Duration::from_secs(3);
/// How long the screen must keep still once the app has read it.
const STILL: Duration = Duration::from_millis(50);
/// How long an app that drew nothing yet has to start drawing.
const REACT: Duration = Duration::from_millis(200);
/// The longest wait once it has read it, for a screen that never keeps still.
const DRAW_LIMIT: Duration = Duration::from_secs(1);
/// Minimum gap between commits to count as a distinct animation frame
/// (avoids counting multiple subsurface commits in the same frame).
const ANIM_FRAME_GAP: Duration = Duration::from_millis(10);
/// Distinct post-read frames that indicate a continuously animating surface
/// (e.g. 60fps canvas, video, CSS spinner) that will never stay still for
/// [`STILL`].
const ANIM_FRAMES: u32 = 5;
/// Minimum elapsed time after the app read input before concluding the
/// surface is continuously animating, so single-shot delayed UI updates
/// still complete cleanly.
const ANIM_MIN_WAIT: Duration = Duration::from_millis(100);
/// Initial fast poll while waiting for a responsive app to read input.
const POLL_FAST: Duration = Duration::from_millis(1);
/// How long to use [`POLL_FAST`] before backing off to [`POLL`].
const FAST_WINDOW: Duration = Duration::from_millis(15);
/// How often to look meanwhile.
const POLL: Duration = Duration::from_millis(5);
/// How many characters of text go to the app at a time: with Shift, about
/// 15 kB of key events, which any app's connection holds.
const TYPE_PART: usize = 100;
/// Maximum interpolated moves per segment of a drag.
const MAX_SEG_STEPS: u32 = 10;
/// Approximate pixel spacing between interpolated points along a drag segment.
const DRAG_PIXEL_STEP: u32 = 20;
/// How many drag motion points go in one compositor request before waiting
/// for the app to read them (small enough that mid-drag stops still halt early).
const MOVE_CHUNK: usize = 3;
/// Minimum spacing between waypoints of a multi-point drag (> 16.67 ms at
/// 60 Hz) so GTK4's frame clock and Chromium's vsync do not coalesce curve
/// points into a single frame.
const CURVE_FRAME_PACE: Duration = Duration::from_millis(20);
/// Brief pause after `Press(first)` on standalone drags so async browser
/// renderers commit `mousedown` before pointer motion leaves the element.
const PRESS_SETTLE: Duration = Duration::from_millis(10);
/// Short settle after the first drag movement past threshold so async Wayland
/// clients (e.g. Chromium HTML5 `dragstart` -> `wl_data_device.start_drag`)
/// install their DnD grab before the pointer reaches the drop target.
const DRAG_START_SETTLE: Duration = Duration::from_millis(40);
/// Brief pause between arriving at the drop target (`wl_data_device.enter`)
/// and sending a follow-up target motion so Chromium dispatches `dragover`
/// before calling `wl_data_offer.set_actions` / `accept`.
const DROP_CONFIRM_PACE: Duration = Duration::from_millis(35);
/// Short dwell at the drag target after the follow-up target motion so async
/// Wayland drag-and-drop clients finish `wl_data_offer.set_actions` and
/// `accept` before `wl_pointer.button(Released)` arrives.
const DROP_DWELL: Duration = Duration::from_millis(85);

/// One compositor request in an action's sequence, plus an optional minimum
/// interval before sending the following part.
pub(crate) struct Part {
    pub(crate) request: Request,
    pub(crate) pace: Duration,
}

impl Part {
    fn immediate(request: Request) -> Self {
        Self {
            request,
            pace: Duration::ZERO,
        }
    }

    fn paced(request: Request, pace: Duration) -> Self {
        Self { request, pace }
    }
}

/// `action` as the requests it goes to the screen in, each sent once the app
/// has read the one before. A drag first positions the pointer at the start so
/// a freshly opened surface processes `wl_pointer.enter` before the button goes
/// down, then presses, sends moves (paced one waypoint per frame for
/// multi-point curves, chunked without frame waits for 2-point straight drags),
/// and releases. Every waypoint is checked before anything is moved or pressed.
pub(crate) fn parts(action: Action, dnd_dwell: bool) -> Result<Vec<Part>, ScreenError> {
    Ok(match action {
        Action::Type(text) if text.chars().count() > TYPE_PART => text
            .chars()
            .collect::<Vec<_>>()
            .chunks(TYPE_PART)
            .map(|part| Part::immediate(Request::Act(Action::Type(part.iter().collect()))))
            .collect(),
        Action::Drag(points) => {
            if points.len() < 2 {
                return Err(ScreenError("a drag needs at least two points".to_owned()));
            }
            for &p in &points {
                if let Some(why) = off_screen(p) {
                    return Err(ScreenError(why));
                }
            }
            let (Some(&first), Some(&last)) = (points.first(), points.last()) else {
                return Err(ScreenError("a drag needs at least two points".to_owned()));
            };
            let along = |a: u32, b: u32, step: u32, total: u32| {
                let (a, b) = (i64::from(a), i64::from(b));
                (a + (b - a) * i64::from(step) / i64::from(total)) as u32
            };
            let interpolate = |a: Point, b: Point| {
                let dist = a.x.abs_diff(b.x).max(a.y.abs_diff(b.y));
                let mut seg = Vec::new();
                if dist > 0 {
                    let steps = dist.div_ceil(DRAG_PIXEL_STEP).clamp(1, MAX_SEG_STEPS);
                    for step in 1..=steps {
                        seg.push(Point {
                            x: along(a.x, b.x, step, steps),
                            y: along(a.y, b.y, step, steps),
                        });
                    }
                }
                seg
            };

            let is_curve = points.len() > 2;
            let mut out = Vec::new();
            // Position the pointer at `first` and let the app read `wl_pointer.enter`
            // before pressing, preventing apps like GTK4/Pinta from drawing from (0, 0).
            out.push(Part::immediate(Request::Act(Action::Move(first))));
            out.push(Part::paced(
                Request::Press(first),
                if dnd_dwell {
                    PRESS_SETTLE
                } else {
                    Duration::ZERO
                },
            ));

            if is_curve {
                let mut segs = Vec::new();
                for pair in points.windows(2) {
                    let seg = interpolate(pair[0], pair[1]);
                    if !seg.is_empty() {
                        segs.push(seg);
                    }
                }
                if segs.is_empty() {
                    segs.push(vec![last]);
                }
                // For standalone curve drags, nudge one interpolated step past the
                // drag threshold and wait `DRAG_START_SETTLE` before sweeping out of
                // the element so HTML5 `dragstart` reliably fires on slow renderers.
                if dnd_dwell && segs[0].len() > 1 {
                    let nudge = segs[0].remove(0);
                    out.push(Part::paced(Request::Moves(vec![nudge]), DRAG_START_SETTLE));
                }
                let last_idx = segs.len().saturating_sub(1);
                for (i, seg) in segs.into_iter().enumerate() {
                    let pace = if dnd_dwell && i == last_idx {
                        DROP_CONFIRM_PACE
                    } else if i < last_idx {
                        CURVE_FRAME_PACE
                    } else {
                        Duration::ZERO
                    };
                    out.push(Part::paced(Request::Moves(seg), pace));
                }
            } else {
                let mut moves = interpolate(first, last);
                if moves.is_empty() {
                    moves.push(last);
                }
                let chunks: Vec<_> = moves.chunks(MOVE_CHUNK).collect();
                let last_idx = chunks.len().saturating_sub(1);
                for (i, chunk) in chunks.into_iter().enumerate() {
                    let pace = if dnd_dwell && i == last_idx {
                        DROP_CONFIRM_PACE
                    } else if dnd_dwell && i == 0 {
                        DRAG_START_SETTLE
                    } else {
                        Duration::ZERO
                    };
                    out.push(Part::paced(Request::Moves(chunk.to_vec()), pace));
                }
            }

            if dnd_dwell {
                // Send a follow-up motion at `last` once `dragenter`/`dragover` has
                // run, then dwell so `wl_data_offer.accept`/`set_actions` arrives
                // before `Release`.
                out.push(Part::paced(Request::Moves(vec![last]), DROP_DWELL));
            }
            out.push(Part::immediate(Request::Release(last)));
            out
        }
        Action::KeyHold { combo, hold_ms } if hold_ms > 0 => vec![
            Part::paced(
                Request::KeyDown(combo.clone()),
                Duration::from_millis(u64::from(hold_ms)),
            ),
            Part::immediate(Request::KeyUp(combo)),
        ],
        Action::KeyHold { combo, .. } => vec![Part::immediate(Request::Act(Action::Key(combo)))],
        action => vec![Part::immediate(Request::Act(action))],
    })
}

impl ScreenChild {
    /// Waits until the app has read the input given so far, or `gate`'s
    /// call is stopped.
    pub(crate) async fn wait_read(
        &self,
        pipe: &mut Option<Pipe>,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        let start = Instant::now();
        while !gate.stopped() && self.status_on(pipe).await?.unread && start.elapsed() < READ_LIMIT
        {
            let step = if start.elapsed() < FAST_WINDOW {
                POLL_FAST
            } else {
                POLL
            };
            tokio::time::sleep(step).await;
        }
        Ok(())
    }

    /// Waits until the screen has settled after an input given when apps had
    /// drawn `since` times, or `gate`'s call is stopped.
    pub(crate) async fn settle(
        &self,
        pipe: &mut Option<Pipe>,
        since: u64,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        let start = Instant::now();
        let mut read = None;
        let mut anim_commits = 0u64;
        let mut anim_frames = 0u32;
        let mut last_frame_at: Option<Instant> = None;
        while !gate.stopped() {
            let status = self.status_on(pipe).await?;
            let now = Instant::now();
            if !status.unread && read.is_none() {
                read = Some(now);
                anim_commits = status.commits;
            }
            let settled = match read {
                None => now - start >= READ_LIMIT,
                Some(read) => {
                    if status.commits > anim_commits {
                        anim_commits = status.commits;
                        if last_frame_at.is_none_or(|prev| now - prev >= ANIM_FRAME_GAP) {
                            anim_frames += 1;
                            last_frame_at = Some(now);
                        }
                    }
                    let still = status.idle.min(now - read);
                    let drew = status.commits > since;
                    let animating = anim_frames >= ANIM_FRAMES && now - read >= ANIM_MIN_WAIT;
                    (still >= STILL && (drew || now - read >= REACT))
                        || animating
                        || now - read >= DRAW_LIMIT
                }
            };
            if settled {
                return Ok(());
            }
            tokio::time::sleep(POLL).await;
        }
        Ok(())
    }
}
