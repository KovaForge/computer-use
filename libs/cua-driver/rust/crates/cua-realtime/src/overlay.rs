// SPDX-License-Identifier: MIT
// Copyright (c) 2026 KovaForge

//! Module 4: System-Wide Transparent Click-Through Overlay.
//!
//! - Renders crisp drawing primitives (labels, rects, circles, freehand paths,
//!   checkboxes, clear) onto a premultiplied RGBA canvas via `tiny-skia` + `fontdue`.
//! - On Linux/Wayland (Omarchy/Hyprland), attaches a native `zwlr_layer_shell_v1`
//!   full-screen `Layer::Overlay` surface with an empty `wl_region` input mask so
//!   all clicks pass straight through to underlying apps.
//! - Degrades cleanly to headless/no-op on unsupported displays while preserving
//!   the cross-platform `OverlayHandle` API for macOS/Windows backends.

use crate::symbiote::{OverlayBackend, SymbioteProfile};
use serde::{Deserialize, Serialize};
use std::sync::mpsc;
use tiny_skia::{Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};
use tracing::{info, warn};

static INTER_FONT_BYTES: &[u8] = include_bytes!("../../cursor-overlay/assets/Inter.ttf");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const CYAN: Self = Self { r: 0, g: 229, b: 255, a: 235 };
    pub const AMBER: Self = Self { r: 255, g: 193, b: 7, a: 240 };
    pub const GREEN: Self = Self { r: 76, g: 217, b: 100, a: 235 };
    pub const WHITE: Self = Self { r: 255, g: 255, b: 255, a: 245 };
    pub const DARK_BG: Self = Self { r: 16, g: 18, b: 24, a: 205 };

    pub fn from_hex(s: &str) -> Result<Self, String> {
        let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
        let parse_byte = |slice: &str| {
            u8::from_str_radix(slice, 16).map_err(|_| format!("invalid hex color '{s}'"))
        };
        match hex.len() {
            3 => {
                let r = parse_byte(&hex[0..1])? * 17;
                let g = parse_byte(&hex[1..2])? * 17;
                let b = parse_byte(&hex[2..3])? * 17;
                Ok(Self { r, g, b, a: 255 })
            }
            6 => Ok(Self {
                r: parse_byte(&hex[0..2])?,
                g: parse_byte(&hex[2..4])?,
                b: parse_byte(&hex[4..6])?,
                a: 255,
            }),
            8 => Ok(Self {
                r: parse_byte(&hex[0..2])?,
                g: parse_byte(&hex[2..4])?,
                b: parse_byte(&hex[4..6])?,
                a: parse_byte(&hex[6..8])?,
            }),
            _ => Err(format!(
                "invalid hex color '{s}'; expected #RGB, #RRGGBB, or #RRGGBBAA"
            )),
        }
    }

    fn to_skia(self) -> Color {
        Color::from_rgba8(self.r, self.g, self.b, self.a)
    }
}

impl<'de> Deserialize<'de> for Rgba {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RgbaInput {
            Hex(String),
            Struct {
                r: u8,
                g: u8,
                b: u8,
                #[serde(default = "default_alpha")]
                a: u8,
            },
        }
        fn default_alpha() -> u8 {
            255
        }
        match RgbaInput::deserialize(deserializer)? {
            RgbaInput::Hex(s) => Rgba::from_hex(&s).map_err(serde::de::Error::custom),
            RgbaInput::Struct { r, g, b, a } => Ok(Rgba { r, g, b, a }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OverlayCommand {
    Label {
        x: f32,
        y: f32,
        text: String,
        #[serde(default = "default_white")]
        color: Rgba,
        #[serde(default = "default_bg")]
        bg_color: Option<Rgba>,
        #[serde(default = "default_font_size")]
        font_size: f32,
    },
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        #[serde(default = "default_cyan")]
        color: Rgba,
        #[serde(default = "default_stroke")]
        stroke_width: f32,
        #[serde(default)]
        fill_color: Option<Rgba>,
    },
    Circle {
        cx: f32,
        cy: f32,
        radius: f32,
        #[serde(default = "default_cyan")]
        color: Rgba,
        #[serde(default = "default_stroke")]
        stroke_width: f32,
    },
    Path {
        points: Vec<(f32, f32)>,
        #[serde(default = "default_amber")]
        color: Rgba,
        #[serde(default = "default_stroke")]
        stroke_width: f32,
    },
    Checkbox {
        x: f32,
        y: f32,
        #[serde(default = "default_checkbox_size")]
        size: f32,
        checked: bool,
        label: String,
        #[serde(default = "default_green")]
        color: Rgba,
    },
    Clear,
    Shutdown,
}

fn default_white() -> Rgba { Rgba::WHITE }
fn default_cyan() -> Rgba { Rgba::CYAN }
fn default_amber() -> Rgba { Rgba::AMBER }
fn default_green() -> Rgba { Rgba::GREEN }
fn default_bg() -> Option<Rgba> { Some(Rgba::DARK_BG) }
fn default_font_size() -> f32 { 20.0 }
fn default_stroke() -> f32 { 3.0 }
fn default_checkbox_size() -> f32 { 22.0 }

/// Retained scene graph rendered into an ARGB/RGBA `tiny_skia::Pixmap`.
pub struct OverlayCanvas {
    pub width: u32,
    pub height: u32,
    items: Vec<OverlayCommand>,
    font: fontdue::Font,
}

impl OverlayCanvas {
    pub fn new(width: u32, height: u32) -> Self {
        let font = fontdue::Font::from_bytes(INTER_FONT_BYTES, fontdue::FontSettings::default())
            .expect("embedded Inter.ttf must be valid");
        Self {
            width: width.max(1),
            height: height.max(1),
            items: Vec::new(),
            font,
        }
    }

    pub fn apply(&mut self, cmd: OverlayCommand) {
        match cmd {
            OverlayCommand::Clear => self.items.clear(),
            OverlayCommand::Shutdown => {}
            other => self.items.push(other),
        }
    }

    pub fn item_count(&self) -> usize {
        self.items.len()
    }

    pub fn render_to_pixmap(&self) -> Option<Pixmap> {
        let mut pixmap = Pixmap::new(self.width, self.height)?;
        for item in &self.items {
            self.draw_item(&mut pixmap, item);
        }
        Some(pixmap)
    }

    fn draw_item(&self, pixmap: &mut Pixmap, cmd: &OverlayCommand) {
        match cmd {
            OverlayCommand::Rect {
                x,
                y,
                w,
                h,
                color,
                stroke_width,
                fill_color,
            } => {
                if let Some(rect) = Rect::from_xywh(*x, *y, (*w).max(1.0), (*h).max(1.0)) {
                    if let Some(fc) = fill_color {
                        let mut p = Paint::default();
                        p.set_color(fc.to_skia());
                        p.anti_alias = true;
                        pixmap.fill_rect(rect, &p, Transform::identity(), None);
                    }
                    let path = PathBuilder::from_rect(rect);
                    let mut p = Paint::default();
                    p.set_color(color.to_skia());
                    p.anti_alias = true;
                    let stroke = Stroke {
                        width: *stroke_width,
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(&path, &p, &stroke, Transform::identity(), None);
                }
            }
            OverlayCommand::Circle {
                cx,
                cy,
                radius,
                color,
                stroke_width,
            } => {
                if let Some(path) = PathBuilder::from_circle(*cx, *cy, (*radius).max(1.0)) {
                    let mut p = Paint::default();
                    p.set_color(color.to_skia());
                    p.anti_alias = true;
                    let stroke = Stroke {
                        width: *stroke_width,
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(&path, &p, &stroke, Transform::identity(), None);
                }
            }
            OverlayCommand::Path {
                points,
                color,
                stroke_width,
            } => {
                if points.len() >= 2 {
                    let mut pb = PathBuilder::new();
                    pb.move_to(points[0].0, points[0].1);
                    for &(px, py) in &points[1..] {
                        pb.line_to(px, py);
                    }
                    if let Some(path) = pb.finish() {
                        let mut p = Paint::default();
                        p.set_color(color.to_skia());
                        p.anti_alias = true;
                        let stroke = Stroke {
                            width: *stroke_width,
                            line_cap: LineCap::Round,
                            line_join: LineJoin::Round,
                            ..Stroke::default()
                        };
                        pixmap.stroke_path(&path, &p, &stroke, Transform::identity(), None);
                    }
                }
            }
            OverlayCommand::Label {
                x,
                y,
                text,
                color,
                bg_color,
                font_size,
            } => {
                self.draw_text_pill(pixmap, *x, *y, text, *color, *bg_color, *font_size);
            }
            OverlayCommand::Checkbox {
                x,
                y,
                size,
                checked,
                label,
                color,
            } => {
                if let Some(rect) = Rect::from_xywh(*x, *y, *size, *size) {
                    let mut bg = Paint::default();
                    bg.set_color(Rgba::DARK_BG.to_skia());
                    pixmap.fill_rect(rect, &bg, Transform::identity(), None);

                    let path = PathBuilder::from_rect(rect);
                    let mut p = Paint::default();
                    p.set_color(color.to_skia());
                    p.anti_alias = true;
                    pixmap.stroke_path(
                        &path,
                        &p,
                        &Stroke { width: 2.5, ..Stroke::default() },
                        Transform::identity(),
                        None,
                    );

                    if *checked {
                        let mut pb = PathBuilder::new();
                        pb.move_to(*x + size * 0.2, *y + size * 0.55);
                        pb.line_to(*x + size * 0.45, *y + size * 0.8);
                        pb.line_to(*x + size * 0.82, *y + size * 0.25);
                        if let Some(check_path) = pb.finish() {
                            pixmap.stroke_path(
                                &check_path,
                                &p,
                                &Stroke {
                                    width: 3.0,
                                    line_cap: LineCap::Round,
                                    line_join: LineJoin::Round,
                                    ..Stroke::default()
                                },
                                Transform::identity(),
                                None,
                            );
                        }
                    }
                }
                self.draw_text_pill(
                    pixmap,
                    *x + *size + 10.0,
                    *y + 2.0,
                    label,
                    Rgba::WHITE,
                    Some(Rgba::DARK_BG),
                    (*size * 0.85).max(14.0),
                );
            }
            OverlayCommand::Clear | OverlayCommand::Shutdown => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_pill(
        &self,
        pixmap: &mut Pixmap,
        x: f32,
        y: f32,
        text: &str,
        color: Rgba,
        bg_color: Option<Rgba>,
        font_size: f32,
    ) {
        let pad_x = 8.0;
        let pad_y = 5.0;
        let mut cursor_x = 0.0f32;
        let glyphs: Vec<(fontdue::Metrics, Vec<u8>, f32)> = text
            .chars()
            .map(|ch| {
                let (m, bmp) = self.font.rasterize(ch, font_size);
                let gx = cursor_x;
                cursor_x += m.advance_width;
                (m, bmp, gx)
            })
            .collect();

        if let Some(bg) = bg_color {
            let pill_w = (cursor_x + pad_x * 2.0).max(20.0);
            let pill_h = font_size + pad_y * 2.0;
            if let Some(rect) = Rect::from_xywh(x, y, pill_w, pill_h) {
                let mut p = Paint::default();
                p.set_color(bg.to_skia());
                p.anti_alias = true;
                let path = PathBuilder::from_rect(rect);
                pixmap.fill_path(&path, &p, FillRule::Winding, Transform::identity(), None);
            }
        }

        let baseline_y = y + pad_y + font_size * 0.82;
        let w = pixmap.width() as i32;
        let h = pixmap.height() as i32;
        let data = pixmap.data_mut();

        for (metrics, bmp, gx) in glyphs {
            let start_x = (x + pad_x + gx) as i32 + metrics.xmin;
            let start_y = baseline_y as i32 - metrics.height as i32 - metrics.ymin;
            for row in 0..metrics.height {
                let py = start_y + row as i32;
                if py < 0 || py >= h {
                    continue;
                }
                for col in 0..metrics.width {
                    let px = start_x + col as i32;
                    if px < 0 || px >= w {
                        continue;
                    }
                    let cov = bmp[row * metrics.width + col] as u32;
                    if cov == 0 {
                        continue;
                    }
                    let alpha = (cov * color.a as u32) / 255;
                    let inv = 255 - alpha;
                    let idx = ((py as usize) * (w as usize) + (px as usize)) * 4;
                    let sr = (color.r as u32 * alpha) / 255;
                    let sg = (color.g as u32 * alpha) / 255;
                    let sb = (color.b as u32 * alpha) / 255;
                    data[idx] = (sr + (data[idx] as u32 * inv) / 255).min(255) as u8;
                    data[idx + 1] = (sg + (data[idx + 1] as u32 * inv) / 255).min(255) as u8;
                    data[idx + 2] = (sb + (data[idx + 2] as u32 * inv) / 255).min(255) as u8;
                    data[idx + 3] = (alpha + (data[idx + 3] as u32 * inv) / 255).min(255) as u8;
                }
            }
        }
    }
}

/// Thread-safe handle for sending live drawing commands to the system-wide overlay.
#[derive(Clone)]
pub struct OverlayHandle {
    tx: mpsc::Sender<OverlayCommand>,
}

impl OverlayHandle {
    pub fn send(&self, cmd: OverlayCommand) {
        let _ = self.tx.send(cmd);
    }

    pub fn clear(&self) {
        self.send(OverlayCommand::Clear);
    }

    pub fn shutdown(&self) {
        self.send(OverlayCommand::Shutdown);
    }

    /// Spawn the best overlay backend selected by the host [`SymbioteProfile`].
    pub fn spawn(profile: &SymbioteProfile) -> Self {
        let (tx, rx) = mpsc::channel::<OverlayCommand>();
        let backend = profile.capabilities.overlay_backend;
        let (w, h) = profile
            .capabilities
            .monitors
            .iter()
            .find(|m| m.primary)
            .or_else(|| profile.capabilities.monitors.first())
            .map(|m| {
                let logical_w = ((m.width as f32) / m.scale.max(1.0)).round() as u32;
                let logical_h = ((m.height as f32) / m.scale.max(1.0)).round() as u32;
                (logical_w.max(640), logical_h.max(480))
            })
            .unwrap_or((1920, 1080));

        std::thread::spawn(move || {
            #[cfg(target_os = "linux")]
            if backend == OverlayBackend::WaylandLayerShell {
                if let Err(err) = wayland_layer::run_wayland_overlay(w, h, rx) {
                    warn!("wayland layer-shell overlay exited: {err}");
                }
                return;
            }

            // Headless / fallback retained-canvas consumer.
            info!(?backend, w, h, "overlay running in headless canvas mode");
            let mut canvas = OverlayCanvas::new(w, h);
            while let Ok(cmd) = rx.recv() {
                if matches!(cmd, OverlayCommand::Shutdown) {
                    break;
                }
                canvas.apply(cmd);
            }
        });

        Self { tx }
    }
}

#[cfg(target_os = "linux")]
mod wayland_layer {
    use super::{OverlayCanvas, OverlayCommand};
    use anyhow::{anyhow, Context, Result};
    use memmap2::MmapMut;
    use std::os::fd::AsFd;
    use std::sync::mpsc::{self, TryRecvError};
    use std::time::Duration;
    use tracing::info;
    use wayland_client::protocol::{
        wl_buffer, wl_compositor, wl_registry, wl_region, wl_shm, wl_shm_pool, wl_surface,
    };
    use wayland_client::{Connection, Dispatch, QueueHandle};
    use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

    struct LayerState {
        compositor: Option<wl_compositor::WlCompositor>,
        shm: Option<wl_shm::WlShm>,
        layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
        configured: bool,
        closed: bool,
        width: u32,
        height: u32,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for LayerState {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor =
                            Some(registry.bind::<wl_compositor::WlCompositor, _, _>(name, version.min(5), qh, ()));
                    }
                    "wl_shm" => {
                        state.shm = Some(registry.bind::<wl_shm::WlShm, _, _>(name, 1, qh, ()));
                    }
                    "zwlr_layer_shell_v1" => {
                        state.layer_shell = Some(registry.bind::<zwlr_layer_shell_v1::ZwlrLayerShellV1, _, _>(
                            name,
                            version.min(4),
                            qh,
                            (),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<wl_compositor::WlCompositor, ()> for LayerState {
        fn event(_: &mut Self, _: &wl_compositor::WlCompositor, _: wl_compositor::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<wl_surface::WlSurface, ()> for LayerState {
        fn event(_: &mut Self, _: &wl_surface::WlSurface, _: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<wl_region::WlRegion, ()> for LayerState {
        fn event(_: &mut Self, _: &wl_region::WlRegion, _: wl_region::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<wl_shm::WlShm, ()> for LayerState {
        fn event(_: &mut Self, _: &wl_shm::WlShm, _: wl_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<wl_shm_pool::WlShmPool, ()> for LayerState {
        fn event(_: &mut Self, _: &wl_shm_pool::WlShmPool, _: wl_shm_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<wl_buffer::WlBuffer, ()> for LayerState {
        fn event(_: &mut Self, _: &wl_buffer::WlBuffer, _: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<zwlr_layer_shell_v1::ZwlrLayerShellV1, ()> for LayerState {
        fn event(_: &mut Self, _: &zwlr_layer_shell_v1::ZwlrLayerShellV1, _: zwlr_layer_shell_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for LayerState {
        fn event(
            state: &mut Self,
            layer_surface: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
            event: zwlr_layer_surface_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                zwlr_layer_surface_v1::Event::Configure {
                    serial,
                    width,
                    height,
                } => {
                    if width > 0 {
                        state.width = width;
                    }
                    if height > 0 {
                        state.height = height;
                    }
                    layer_surface.ack_configure(serial);
                    state.configured = true;
                }
                zwlr_layer_surface_v1::Event::Closed => {
                    state.closed = true;
                }
                _ => {}
            }
        }
    }

    pub fn run_wayland_overlay(
        initial_w: u32,
        initial_h: u32,
        rx: mpsc::Receiver<OverlayCommand>,
    ) -> Result<()> {
        let conn = Connection::connect_to_env().context("failed to connect to Wayland display")?;
        let mut queue = conn.new_event_queue::<LayerState>();
        let qh = queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());

        let mut state = LayerState {
            compositor: None,
            shm: None,
            layer_shell: None,
            configured: false,
            closed: false,
            width: initial_w,
            height: initial_h,
        };
        queue.roundtrip(&mut state)?;

        let compositor = state
            .compositor
            .clone()
            .ok_or_else(|| anyhow!("compositor lacks wl_compositor"))?;
        let shm = state
            .shm
            .clone()
            .ok_or_else(|| anyhow!("compositor lacks wl_shm"))?;
        let layer_shell = state
            .layer_shell
            .clone()
            .ok_or_else(|| anyhow!("compositor lacks zwlr_layer_shell_v1"))?;

        let surface = compositor.create_surface(&qh, ());
        // Empty input region -> 100% click-through to all apps underneath!
        let empty_region = compositor.create_region(&qh, ());
        surface.set_input_region(Some(&empty_region));

        let layer_surface = layer_shell.get_layer_surface(
            &surface,
            None,
            zwlr_layer_shell_v1::Layer::Overlay,
            "cua-realtime-overlay".into(),
            &qh,
            (),
        );
        layer_surface.set_anchor(
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Bottom
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
        );
        layer_surface.set_exclusive_zone(-1);
        layer_surface.set_keyboard_interactivity(
            zwlr_layer_surface_v1::KeyboardInteractivity::None,
        );
        surface.commit();

        while !state.configured && !state.closed {
            queue.blocking_dispatch(&mut state)?;
        }
        if state.closed {
            return Ok(());
        }

        let w = state.width;
        let h = state.height;
        info!(w, h, "native Wayland click-through overlay active (zwlr_layer_shell_v1)");

        let stride = (w * 4) as i32;
        let buf_size = (w as usize) * (h as usize) * 4;
        let tmp = tempfile::tempfile()?;
        tmp.set_len(buf_size as u64)?;
        let mut mmap = unsafe { MmapMut::map_mut(&tmp)? };
        let pool = shm.create_pool(tmp.as_fd(), buf_size as i32, &qh, ());
        let buffer = pool.create_buffer(0, w as i32, h as i32, stride, wl_shm::Format::Argb8888, &qh, ());

        let mut canvas = OverlayCanvas::new(w, h);
        paint_surface(&canvas, &mut mmap, &surface, &buffer, w, h);
        queue.flush()?;

        loop {
            let mut dirty = false;
            match rx.recv_timeout(Duration::from_millis(16)) {
                Ok(OverlayCommand::Shutdown) => break,
                Ok(cmd) => {
                    canvas.apply(cmd);
                    dirty = true;
                    loop {
                        match rx.try_recv() {
                            Ok(OverlayCommand::Shutdown) => return Ok(()),
                            Ok(more) => canvas.apply(more),
                            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if dirty {
                paint_surface(&canvas, &mut mmap, &surface, &buffer, w, h);
            }
            queue.dispatch_pending(&mut state)?;
            queue.flush()?;
            if state.closed {
                break;
            }
        }
        Ok(())
    }

    fn paint_surface(
        canvas: &OverlayCanvas,
        mmap: &mut MmapMut,
        surface: &wl_surface::WlSurface,
        buffer: &wl_buffer::WlBuffer,
        w: u32,
        h: u32,
    ) {
        if let Some(pixmap) = canvas.render_to_pixmap() {
            // Convert tiny-skia premultiplied RGBA -> Wayland ARGB8888 (little-endian BGRA).
            let src = pixmap.data();
            for (s, d) in src.chunks_exact(4).zip(mmap.chunks_exact_mut(4)) {
                d[0] = s[2]; // B
                d[1] = s[1]; // G
                d[2] = s[0]; // R
                d[3] = s[3]; // A
            }
            surface.attach(Some(buffer), 0, 0);
            surface.damage_buffer(0, 0, w as i32, h as i32);
            surface.commit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_renders_all_skydive_primitives_and_clears() {
        let mut canvas = OverlayCanvas::new(800, 600);
        canvas.apply(OverlayCommand::Rect {
            x: 40.0,
            y: 40.0,
            w: 220.0,
            h: 120.0,
            color: Rgba::CYAN,
            stroke_width: 3.0,
            fill_color: None,
        });
        canvas.apply(OverlayCommand::Circle {
            cx: 400.0,
            cy: 300.0,
            radius: 45.0,
            color: Rgba::AMBER,
            stroke_width: 3.0,
        });
        canvas.apply(OverlayCommand::Path {
            points: vec![(50.0, 500.0), (150.0, 460.0), (260.0, 510.0)],
            color: Rgba::GREEN,
            stroke_width: 4.0,
        });
        canvas.apply(OverlayCommand::Label {
            x: 60.0,
            y: 60.0,
            text: "Skydive Symbiote Active".into(),
            color: Rgba::WHITE,
            bg_color: Some(Rgba::DARK_BG),
            font_size: 20.0,
        });
        canvas.apply(OverlayCommand::Checkbox {
            x: 60.0,
            y: 120.0,
            size: 22.0,
            checked: true,
            label: "Click-through verified".into(),
            color: Rgba::GREEN,
        });

        let pm = canvas.render_to_pixmap().unwrap();
        let non_transparent = pm.data().chunks_exact(4).filter(|px| px[3] > 0).count();
        assert!(non_transparent > 1000, "expected rendered overlay pixels");

        canvas.apply(OverlayCommand::Clear);
        assert_eq!(canvas.item_count(), 0);
        let cleared = canvas.render_to_pixmap().unwrap();
        assert!(cleared.data().iter().all(|&b| b == 0));
    }
}
