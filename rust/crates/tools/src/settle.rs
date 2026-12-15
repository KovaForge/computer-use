//! Settling: after a replayed step, waiting for the screen to stop changing
//! instead of repeating the pauses of the recording. Not a tool.

use std::time::Duration;

use ports::{Png, Screen};
use tokio::time::{Instant, sleep_until};

/// How a replay waits for the screen to settle after each step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settle {
    /// Between two looks at the screen.
    pub interval: Duration,
    /// The longest the wait after one step lasts.
    pub limit: Duration,
}

impl Settle {
    /// The daemon's: 100 ms and 3 s.
    pub const REPLAY: Settle = Settle {
        interval: Duration::from_millis(100),
        limit: Duration::from_secs(3),
    };
}

/// Waits until two looks in a row at `screen` show the same pixels, until
/// `settle.limit` has passed, or until a look fails.
pub(crate) async fn wait(screen: &dyn Screen, settle: Settle) {
    let end = Instant::now() + settle.limit;
    let Ok(mut prev_shot) = screen.screenshot().await else {
        return;
    };
    let Some(mut prev_pixels) = decode(&prev_shot) else {
        return;
    };
    loop {
        let next = Instant::now() + settle.interval;
        if next >= end {
            sleep_until(end).await;
            return;
        }
        sleep_until(next).await;
        let Ok(shot) = screen.screenshot().await else {
            return;
        };
        if shot == prev_shot {
            return;
        }
        let Some(now_pixels) = decode(&shot) else {
            return;
        };
        if now_pixels == prev_pixels {
            return;
        }
        prev_shot = shot;
        prev_pixels = now_pixels;
    }
}

#[derive(PartialEq, Eq)]
struct Pixels {
    width: u32,
    height: u32,
    color: png::ColorType,
    data: Vec<u8>,
}

fn decode(shot: &Png) -> Option<Pixels> {
    let mut decoder = png::Decoder::new(shot.0.as_slice());
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut data = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut data).ok()?;
    data.truncate(frame.buffer_size());
    Some(Pixels {
        width: frame.width,
        height: frame.height,
        color: frame.color_type,
        data,
    })
}
