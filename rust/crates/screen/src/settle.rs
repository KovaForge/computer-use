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

/// `action` as the requests it goes to the screen in, each sent once the app
/// has read the one before. A drag goes as a press, chunked moves and a
/// release, so an app can start a drag while the button is down; every
/// waypoint is checked before anything is pressed.
pub(crate) fn parts(action: Action) -> Result<Vec<Request>, ScreenError> {
    Ok(match action {
        Action::Type(text) if text.chars().count() > TYPE_PART => text
            .chars()
            .collect::<Vec<_>>()
            .chunks(TYPE_PART)
            .map(|part| Request::Act(Action::Type(part.iter().collect())))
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
            let along = |a: u32, b: u32, step: u32, total: u32| {
                let (a, b) = (i64::from(a), i64::from(b));
                (a + (b - a) * i64::from(step) / i64::from(total)) as u32
            };
            let mut moves = Vec::new();
            for pair in points.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let dist = a.x.abs_diff(b.x).max(a.y.abs_diff(b.y));
                if dist == 0 {
                    continue;
                }
                let steps = dist.div_ceil(DRAG_PIXEL_STEP).clamp(1, MAX_SEG_STEPS);
                for step in 1..=steps {
                    moves.push(Point {
                        x: along(a.x, b.x, step, steps),
                        y: along(a.y, b.y, step, steps),
                    });
                }
            }
            let (Some(&first), Some(&last)) = (points.first(), points.last()) else {
                return Err(ScreenError("a drag needs at least two points".to_owned()));
            };
            if moves.is_empty() {
                moves.push(last);
            }
            let mut out = Vec::with_capacity(2 + moves.len().div_ceil(MOVE_CHUNK));
            out.push(Request::Press(first));
            for chunk in moves.chunks(MOVE_CHUNK) {
                out.push(Request::Moves(chunk.to_vec()));
            }
            out.push(Request::Release(last));
            out
        }
        action => vec![Request::Act(action)],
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
        self.settle_inner(pipe, Some(since), gate).await
    }

    /// Waits until apps stop drawing (`idle >= STILL`) without the 200ms
    /// `REACT` wait — for operations that already painted (e.g. `open_url`
    /// after `TWO_FRAMES`).
    pub(crate) async fn settle_idle(
        &self,
        pipe: &mut Option<Pipe>,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        self.settle_inner(pipe, None, gate).await
    }

    async fn settle_inner(
        &self,
        pipe: &mut Option<Pipe>,
        since: Option<u64>,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        let start = Instant::now();
        let mut read = None;
        while !gate.stopped() {
            let status = self.status_on(pipe).await?;
            let now = Instant::now();
            if !status.unread {
                read.get_or_insert(now);
            }
            let settled = match read {
                None => now - start >= READ_LIMIT,
                Some(read) => {
                    let still = status.idle.min(now - read);
                    let ready = match since {
                        Some(before) => status.commits > before || now - read >= REACT,
                        None => true,
                    };
                    (still >= STILL && ready) || now - read >= DRAW_LIMIT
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
