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
    if !has_png_header(&prev_shot) {
        return;
    }
    // Defer full CPU PNG decoding until two consecutive shots actually differ
    // in bytes: when the screen is already settled, `shot == prev_shot`
    // short-circuits without decompressing any pixels.
    let mut prev_pixels: Option<Pixels> = None;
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
        let prev = match prev_pixels.take() {
            Some(pixels) => pixels,
            None => match decode(&prev_shot) {
                Some(pixels) => pixels,
                None => return,
            },
        };
        let Some(now_pixels) = decode(&shot) else {
            return;
        };
        if now_pixels == prev {
            return;
        }
        prev_shot = shot;
        prev_pixels = Some(now_pixels);
    }
}

fn has_png_header(shot: &Png) -> bool {
    png::Decoder::new(shot.0.as_slice()).read_info().is_ok()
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
