//! A session's recorded steps: every call of an action tool that worked,
//! with its full arguments and, for a targeted one, a small reference image
//! of what its target looked like just before it acted. In memory only, for
//! as long as whoever owns the [`Recording`] (the daemon's session gate)
//! keeps it.

use std::collections::{HashSet, VecDeque};
use std::sync::{Mutex, PoisonError};

use ports::{Png, Screen};
use serde_json::{Map, Value};

use crate::args;

/// The most steps a recording keeps: adding one more drops the oldest.
pub(crate) const MAX_STEPS: usize = 1000;

/// The width and height of a reference image, in pixels.
const SIDE: u32 = 64;

/// The tools whose calls that worked are recorded.
const RECORDED: [&str; 10] = [
    "launch_app",
    "click",
    "move",
    "type",
    "key",
    "scroll",
    "drag",
    "open_url",
    "press_control",
    "focus_window",
];

/// One session's recorded steps, oldest first, in memory only.
#[derive(Debug, Default)]
pub struct Recording {
    steps: Mutex<Steps>,
}

#[derive(Debug, Default)]
struct Steps {
    kept: VecDeque<RecordedStep>,
    /// How many steps were ever added.
    added: u64,
    /// Secret values passed through `run_workflow`: never allowed in `fixed`
    /// and always kept as `Kind::Secret` if the session is later saved.
    secrets: HashSet<String>,
}

/// One recorded step.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedStep {
    /// 1 for the session's first recorded step, then 2, 3, …; never reused.
    pub number: u64,
    /// The tool that ran: "click", "type", … (a batch's step: its `action`).
    pub tool: String,
    /// The call's arguments exactly as the tool got them, unredacted.
    pub arguments: Map<String, Value>,
    /// Around the target, for `click`, `scroll` and `drag`; else `None`.
    pub reference: Option<Reference>,
}

/// A 64×64 window of the screen around a step's target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The window's top-left corner on the screen, in pixels.
    pub left: u32,
    pub top: u32,
    /// 64 × 64 pixels, 8-bit RGBA, rows top to bottom: 16,384 bytes.
    pub rgba: Vec<u8>,
}

impl Recording {
    pub fn new() -> Self {
        Self::default()
    }

    /// A copy of the steps kept, oldest first.
    pub fn steps(&self) -> Vec<RecordedStep> {
        self.lock().kept.iter().cloned().collect()
    }

    /// Adds a step of `tool` with `arguments`, dropping the oldest if full;
    /// the step's number.
    pub(crate) fn add(
        &self,
        tool: &str,
        arguments: Map<String, Value>,
        reference: Option<Reference>,
    ) -> u64 {
        let mut steps = self.lock();
        steps.added += 1;
        let number = steps.added;
        if steps.kept.len() >= MAX_STEPS {
            steps.kept.pop_front();
        }
        steps.kept.push_back(RecordedStep {
            number,
            tool: tool.to_owned(),
            arguments,
            reference,
        });
        number
    }

    /// Marks `value` as a secret from a replayed workflow so `save_workflow`
    /// can never write it in plain text (`fixed`) or downgrade it to `text`.
    pub(crate) fn taint_secret(&self, value: String) {
        let mut steps = self.lock();
        if steps.secrets.len() >= MAX_STEPS {
            let live: HashSet<&str> = steps
                .kept
                .iter()
                .filter_map(crate::workflow::slot_text)
                .collect();
            let keep: HashSet<String> = steps
                .secrets
                .iter()
                .filter(|s| live.contains(s.as_str()))
                .cloned()
                .collect();
            steps.secrets = keep;
        }
        steps.secrets.insert(value);
    }

    /// Whether `value` was supplied as a `secret` input to `run_workflow` in
    /// this session.
    pub(crate) fn is_secret(&self, value: &str) -> bool {
        self.lock().secrets.contains(value)
    }

    /// All secret values tainted in this session.
    pub(crate) fn tainted_secrets(&self) -> Vec<String> {
        self.lock().secrets.iter().cloned().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Steps> {
        // A panic while holding the lock leaves the steps whole: each change
        // is one push and at most one pop.
        self.steps.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether a call of `tool` that worked is recorded.
pub(crate) fn records(tool: &str) -> bool {
    RECORDED.contains(&tool)
}

/// Rewrites a `press_control` call invoked by volatile `id` to use the
/// control's unambiguous semantic `name` so replaying works in fresh sessions
/// without calling `controls` first, preserving `text`, `enter`, and other
/// arguments.
pub(crate) fn canonicalize_press_control(
    args: &Map<String, Value>,
    canonical_name: &str,
) -> Option<Map<String, Value>> {
    let name = canonical_name.trim();
    if name.is_empty() || args.get("id").is_none_or(Value::is_null) {
        return None;
    }
    let mut rewritten = args.clone();
    rewritten.remove("id");
    rewritten.insert("name".to_owned(), Value::String(name.to_owned()));
    Some(rewritten)
}

/// The arguments recorded for `tool`. For `focus_window` called by volatile
/// window `id`, resolves the target window's semantic `app` and `title` so
/// replayed workflows do not depend on per-session window ids.
pub(crate) async fn recorded_args(
    tool: &str,
    args: &Map<String, Value>,
    screen: &dyn Screen,
) -> Map<String, Value> {
    if tool == "focus_window"
        && let Some(id) = args.get("id").and_then(Value::as_u64)
        && let Ok(windows) = screen.windows().await
        && let Some(win) = windows.iter().find(|w| w.id == id)
    {
        let mut semantic = Map::new();
        let app = win
            .app
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| (!win.app_id.is_empty()).then_some(win.app_id.as_str()));
        if let Some(app) = app {
            semantic.insert("app".to_owned(), Value::from(app));
        }
        if !win.title.is_empty() {
            semantic.insert("title".to_owned(), Value::from(win.title.as_str()));
        }
        if !semantic.is_empty() {
            if let Some(shot) = args.get("screenshot") {
                semantic.insert("screenshot".to_owned(), shot.clone());
            }
            return semantic;
        }
    }
    args.clone()
}

/// The reference image for a call of `tool` with `args`, cut from a
/// screenshot of `screen` taken now; `None` for a tool without a target, or
/// if the screenshot can't be taken or read.
pub(crate) async fn reference(
    tool: &str,
    args: &Map<String, Value>,
    screen: &dyn Screen,
) -> Option<Reference> {
    let target = match tool {
        "click" | "scroll" => args::point(args, "x", "y").ok()?,
        "drag" => crate::drag::parse_points(args).ok()?.into_iter().next()?,
        _ => return None,
    };
    if let Ok(Some(patch)) = screen.reference_crop(target.x, target.y, SIDE).await {
        return Some(Reference {
            left: patch.left,
            top: patch.top,
            rgba: patch.rgba,
        });
    }
    let shot = screen.screenshot().await.ok()?;
    window(&shot, target.x, target.y)
}

/// The 64×64 window of `shot` centred on (`x`, `y`), moved inward to stay
/// on the screen. Decodes only the rows down to the window's last.
fn window(shot: &Png, x: u32, y: u32) -> Option<Reference> {
    let (width, height) = png_dimensions(&shot.0)?;
    let start = |at: u32, size: u32| at.saturating_sub(SIDE / 2).min(size.saturating_sub(SIDE));
    let (left, top) = (start(x, width), start(y, height));
    let rgba = crop_rgba(shot, left, top, SIDE)?;
    Some(Reference { left, top, rgba })
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let decoder = png::Decoder::new(bytes);
    let reader = decoder.read_info().ok()?;
    let info = reader.info();
    Some((info.width, info.height))
}

/// Decodes a `side`×`side` 8-bit RGBA crop of `shot` starting at (`left`, `top`).
/// Off-image pixels are zeroed. Stops decoding right after row `top + side`.
pub(crate) fn crop_rgba(shot: &Png, left: u32, top: u32, side: u32) -> Option<Vec<u8>> {
    let mut decoder = png::Decoder::new(shot.0.as_slice());
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let (width, height, interlaced) = {
        let info = reader.info();
        (info.width, info.height, info.interlaced)
    };
    let channels = color_channels(reader.output_color_type().0)?;
    let side_usize = side as usize;
    let mut rgba = vec![0; side_usize * side_usize * 4];
    let mut put = |row: u32, data: &[u8]| {
        let Some(at) = row.checked_sub(top).filter(|r| *r < side) else {
            return;
        };
        for col in 0..side.min(width.saturating_sub(left)) {
            let from = (left + col) as usize * channels;
            let Some(pixel) = data.get(from..from + channels).and_then(to_rgba) else {
                return;
            };
            let to = (at as usize * side_usize + col as usize) * 4;
            if let Some(out) = rgba.get_mut(to..to + 4) {
                out.copy_from_slice(&pixel);
            }
        }
    };
    let last = top.saturating_add(side).min(height);
    if interlaced {
        let mut frame = vec![0; reader.output_buffer_size()];
        let line = reader.next_frame(&mut frame).ok()?.line_size;
        for row in top..last {
            let from = row as usize * line;
            put(row, frame.get(from..from + line)?);
        }
    } else {
        for row in 0..last {
            let data = reader.next_row().ok()??;
            put(row, data.data());
        }
    }
    Some(rgba)
}

/// Decodes a PNG that must be exactly `side`×`side`, returning 8-bit RGBA.
pub(crate) fn decode_rgba_exact(bytes: &[u8], side: u32) -> Option<Vec<u8>> {
    let (w, h) = png_dimensions(bytes)?;
    if (w, h) != (side, side) {
        return None;
    }
    crop_rgba(&Png(bytes.to_vec()), 0, 0, side)
}

fn color_channels(color: png::ColorType) -> Option<usize> {
    match color {
        png::ColorType::Grayscale => Some(1),
        png::ColorType::GrayscaleAlpha => Some(2),
        png::ColorType::Rgb => Some(3),
        png::ColorType::Rgba => Some(4),
        png::ColorType::Indexed => None,
    }
}

fn to_rgba(px: &[u8]) -> Option<[u8; 4]> {
    match *px {
        [g] => Some([g, g, g, 255]),
        [g, a] => Some([g, g, g, a]),
        [r, g, b] => Some([r, g, b, 255]),
        [r, g, b, a] => Some([r, g, b, a]),
        _ => None,
    }
}
