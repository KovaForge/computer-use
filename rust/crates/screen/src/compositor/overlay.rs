//! Live-view visual overlay: glowing agent cursor and 60fps expanding click/scroll
//! ripple rings on click-through subsurfaces of the user's live-view window
//! (above `picture.surface`, below `banner.strips`, never in agent screenshots).

use std::fs::File;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

use ports::{Button, Point};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::QueueHandle;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_shm, wl_subcompositor, wl_subsurface, wl_surface,
};

use crate::state::{HEIGHT, State, WIDTH};

const CURSOR_SIZE: i32 = 36;
const CURSOR_BYTES: usize = (CURSOR_SIZE * CURSOR_SIZE * 4) as usize;
const HOTSPOT: (i32, i32) = (8, 6);

const RIPPLE_SIZE: i32 = 128;
const RIPPLE_BYTES: usize = (RIPPLE_SIZE * RIPPLE_SIZE * 4) as usize;
const RIPPLE_DURATION: Duration = Duration::from_millis(420);

/// Buffer release base index (after `view.rs`'s 0..=3).
pub const RIPPLE_BUF_BASE: usize = 4;
const OVERLAY_MEM_BYTES: usize = 2 * CURSOR_BYTES + 2 * RIPPLE_BYTES;

#[derive(Clone, Copy)]
pub enum PulseKind {
    LeftClick,
    RightClick,
    DoubleOrDrag,
    Scroll,
}

impl PulseKind {
    fn rgb(self) -> (f32, f32, f32) {
        match self {
            PulseKind::LeftClick => (0.20, 0.85, 1.00),
            PulseKind::RightClick => (0.76, 0.45, 1.00),
            PulseKind::DoubleOrDrag => (0.25, 0.95, 0.65),
            PulseKind::Scroll => (1.00, 0.72, 0.22),
        }
    }
}

#[derive(Clone, Copy)]
struct Ripple {
    at: Point,
    kind: PulseKind,
    started: Instant,
}

#[derive(Default)]
pub struct AgentOverlay {
    cursor: Option<Point>,
    pressed: bool,
    ripple: Option<Ripple>,
}

impl AgentOverlay {
    pub fn is_animating(&self) -> bool {
        self.ripple.is_some()
    }
}

struct SubLayer {
    surface: wl_surface::WlSurface,
    place: wl_subsurface::WlSubsurface,
    attached: bool,
    pos: Option<(i32, i32)>,
}

impl SubLayer {
    fn new(
        compositor: &wl_compositor::WlCompositor,
        subcompositor: &wl_subcompositor::WlSubcompositor,
        window: &wl_surface::WlSurface,
        qh: &QueueHandle<State>,
    ) -> Self {
        let surface = compositor.create_surface(qh, ());
        let place = subcompositor.get_subsurface(&surface, window, qh, ());
        place.set_desync();
        let empty = compositor.create_region(qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        Self {
            surface,
            place,
            attached: false,
            pos: None,
        }
    }

    fn commit(
        &mut self,
        parent: &wl_surface::WlSurface,
        buf: &wl_buffer::WlBuffer,
        pos: (i32, i32),
        size: i32,
    ) {
        let moved = self.pos != Some(pos);
        if moved {
            self.place.set_position(pos.0, pos.1);
            self.pos = Some(pos);
        }
        self.surface.attach(Some(buf), 0, 0);
        self.surface.damage_buffer(0, 0, size, size);
        self.surface.commit();
        if moved {
            parent.commit();
        }
        self.attached = true;
    }

    fn detach(&mut self) {
        if self.attached {
            self.surface.attach(None, 0, 0);
            self.surface.commit();
            self.attached = false;
            self.pos = None;
        }
    }
}

pub struct ViewOverlay {
    memory: File,
    window: wl_surface::WlSurface,
    cursor: SubLayer,
    cursor_bufs: [wl_buffer::WlBuffer; 2],
    ripple: SubLayer,
    ripple_bufs: [wl_buffer::WlBuffer; 2],
    ripple_busy: [bool; 2],
    scratch: Vec<u8>,
}

impl ViewOverlay {
    pub fn new(
        compositor: &wl_compositor::WlCompositor,
        subcompositor: &wl_subcompositor::WlSubcompositor,
        shm: &wl_shm::WlShm,
        window: &wl_surface::WlSurface,
        qh: &QueueHandle<State>,
    ) -> Result<Self, String> {
        let memory = File::from(
            memfd_create("hypr-computer-overlay", MemfdFlags::CLOEXEC)
                .map_err(|e| e.to_string())?,
        );
        memory
            .set_len(OVERLAY_MEM_BYTES as u64)
            .map_err(|e| e.to_string())?;
        memory
            .write_all_at(&rasterize_cursor((0.20, 0.85, 1.00)), 0)
            .map_err(|e| e.to_string())?;
        memory
            .write_all_at(&rasterize_cursor((0.25, 0.95, 0.65)), CURSOR_BYTES as u64)
            .map_err(|e| e.to_string())?;

        let pool = shm.create_pool(memory.as_fd(), OVERLAY_MEM_BYTES as i32, qh, ());
        let cursor_bufs = [0, 1].map(|i| {
            pool.create_buffer(
                (i * CURSOR_BYTES) as i32,
                CURSOR_SIZE,
                CURSOR_SIZE,
                CURSOR_SIZE * 4,
                wl_shm::Format::Argb8888,
                qh,
                RIPPLE_BUF_BASE + 2 + i,
            )
        });
        let ripple_bufs = [0, 1].map(|i| {
            pool.create_buffer(
                (2 * CURSOR_BYTES + i * RIPPLE_BYTES) as i32,
                RIPPLE_SIZE,
                RIPPLE_SIZE,
                RIPPLE_SIZE * 4,
                wl_shm::Format::Argb8888,
                qh,
                RIPPLE_BUF_BASE + i,
            )
        });
        pool.destroy();

        let ripple = SubLayer::new(compositor, subcompositor, window, qh);
        let cursor = SubLayer::new(compositor, subcompositor, window, qh);
        Ok(Self {
            memory,
            window: window.clone(),
            cursor,
            cursor_bufs,
            ripple,
            ripple_bufs,
            ripple_busy: [false; 2],
            scratch: vec![0; RIPPLE_BYTES],
        })
    }

    pub fn release_buffer(&mut self, index: usize) {
        if let Some(busy) = index
            .checked_sub(RIPPLE_BUF_BASE)
            .and_then(|slot| self.ripple_busy.get_mut(slot))
        {
            *busy = false;
        }
    }

    pub fn hide(&mut self) {
        self.cursor.detach();
        self.ripple.detach();
    }

    pub fn sync_cursor(
        &mut self,
        fit: ((i32, i32), (i32, i32)),
        cursor: Option<Point>,
        pressed: bool,
        hidden: bool,
    ) {
        if hidden {
            return self.hide();
        }
        let Some(pt) = cursor else { return };
        let pos = clamped_pos(fit, pt, HOTSPOT, CURSOR_SIZE);
        self.cursor.commit(
            &self.window,
            &self.cursor_bufs[usize::from(pressed)],
            pos,
            CURSOR_SIZE,
        );
    }

    fn draw_ripple(&mut self, fit: ((i32, i32), (i32, i32)), ripple: Ripple, progress: f32) {
        let Some(slot) = self.ripple_busy.iter().position(|b| !b) else {
            return;
        };
        rasterize_ripple(&mut self.scratch, ripple.kind.rgb(), progress);
        let offset = (2 * CURSOR_BYTES + slot * RIPPLE_BYTES) as u64;
        if self.memory.write_all_at(&self.scratch, offset).is_err() {
            return;
        }
        let pos = clamped_pos(
            fit,
            ripple.at,
            (RIPPLE_SIZE / 2, RIPPLE_SIZE / 2),
            RIPPLE_SIZE,
        );
        self.ripple_busy[slot] = true;
        self.ripple
            .commit(&self.window, &self.ripple_bufs[slot], pos, RIPPLE_SIZE);
    }
}

impl State {
    fn pulse(&mut self, at: Point, pressed: bool, kind: Option<PulseKind>) {
        self.overlay.cursor = Some(at);
        self.overlay.pressed = pressed;
        if let Some(kind) = kind {
            self.overlay.ripple = Some(Ripple {
                at,
                kind,
                started: Instant::now(),
            });
        }
        self.sync_view_overlay();
        if kind.is_some() {
            self.tick_view_overlay();
        }
    }

    pub fn note_agent_move(&mut self, to: Point) {
        self.pulse(to, self.overlay.pressed, None);
    }

    pub fn note_agent_click(&mut self, at: Point, button: Button, count: u32) {
        let kind = if count > 1 {
            PulseKind::DoubleOrDrag
        } else if button == Button::Right {
            PulseKind::RightClick
        } else {
            PulseKind::LeftClick
        };
        self.pulse(at, false, Some(kind));
    }

    pub fn note_agent_press(&mut self, at: Point) {
        self.pulse(at, true, Some(PulseKind::DoubleOrDrag));
    }

    pub fn note_agent_release(&mut self, at: Point) {
        self.note_agent_release_at(Some(at));
    }

    /// FORK PATCH: #3: keeps the cursor pressed while any agent button remains held.
    pub fn note_agent_release_at(&mut self, at: Option<Point>) {
        if let Some(pos) = at.or(self.overlay.cursor) {
            let pressed = !self.held_buttons.is_empty();
            self.pulse(pos, pressed, None);
        } else {
            self.overlay.pressed = !self.held_buttons.is_empty();
            self.sync_view_overlay();
        }
    }

    pub fn note_agent_scroll(&mut self, at: Point) {
        self.pulse(at, self.overlay.pressed, Some(PulseKind::Scroll));
    }

    pub fn sync_view_overlay(&mut self) {
        let hidden = self.user.has_screen;
        if let Some(view) = &mut self.view
            && view.configured
        {
            view.overlay
                .sync_cursor(view.fit, self.overlay.cursor, self.overlay.pressed, hidden);
        }
    }

    pub fn tick_view_overlay(&mut self) {
        let Some(ripple) = self.overlay.ripple else {
            return;
        };
        let elapsed = ripple.started.elapsed();
        if self.user.has_screen || elapsed >= RIPPLE_DURATION {
            self.overlay.ripple = None;
            if let Some(view) = &mut self.view
                && view.configured
            {
                view.overlay.ripple.detach();
            }
            return;
        }
        let progress = elapsed.as_secs_f32() / RIPPLE_DURATION.as_secs_f32();
        if let Some(view) = &mut self.view
            && view.configured
        {
            view.overlay.draw_ripple(view.fit, ripple, progress);
        }
    }
}

fn clamped_pos(
    fit: ((i32, i32), (i32, i32)),
    pt: Point,
    anchor: (i32, i32),
    size: i32,
) -> (i32, i32) {
    let ((ox, oy), (fw, fh)) = fit;
    let vx = ox + (i64::from(pt.x) * i64::from(fw) / i64::from(WIDTH)) as i32;
    let vy = oy + (i64::from(pt.y) * i64::from(fh) / i64::from(HEIGHT)) as i32;
    (
        (vx - anchor.0).clamp(ox, (ox + fw - size).max(ox)),
        (vy - anchor.1).clamp(oy, (oy + fh - size).max(oy)),
    )
}

#[inline]
fn premul(r: f32, g: f32, b: f32, a: f32) -> [u8; 4] {
    let a = a.clamp(0.0, 1.0);
    [
        (b.clamp(0.0, 1.0) * a * 255.0).round() as u8,
        (g.clamp(0.0, 1.0) * a * 255.0).round() as u8,
        (r.clamp(0.0, 1.0) * a * 255.0).round() as u8,
        (a * 255.0).round() as u8,
    ]
}

fn rasterize_cursor(accent: (f32, f32, f32)) -> Vec<u8> {
    const POLY: &[(f32, f32)] = &[
        (0.0, 0.0),
        (0.0, 18.0),
        (4.8, 13.8),
        (8.4, 21.0),
        (11.0, 19.6),
        (7.4, 12.6),
        (13.2, 12.2),
    ];
    let mut buf = vec![0u8; CURSOR_BYTES];
    let size = CURSOR_SIZE as usize;
    for y in 0..size {
        for x in 0..size {
            let d = sd_polygon(
                x as f32 - HOTSPOT.0 as f32,
                y as f32 - HOTSPOT.1 as f32,
                POLY,
            );
            let px = if d <= -0.5 {
                premul(1.0, 1.0, 1.0, 0.98)
            } else if d <= 1.2 {
                let v = 1.0 - ((d + 0.5) / 1.7).clamp(0.0, 1.0) * 0.90;
                premul(v, v, v, 0.96)
            } else if d <= 5.5 {
                premul(
                    accent.0,
                    accent.1,
                    accent.2,
                    (1.0 - (d - 1.2) / 4.3).powi(2) * 0.55,
                )
            } else {
                [0; 4]
            };
            let idx = (y * size + x) * 4;
            buf[idx..idx + 4].copy_from_slice(&px);
        }
    }
    buf
}

fn sd_polygon(px: f32, py: f32, v: &[(f32, f32)]) -> f32 {
    let (mut min_d2, mut sign, mut j) = (f32::INFINITY, 1.0f32, v.len() - 1);
    for (i, &(bx, by)) in v.iter().enumerate() {
        let (ax, ay) = v[j];
        let (ex, ey, wx, wy) = (bx - ax, by - ay, px - ax, py - ay);
        let denom = ex * ex + ey * ey;
        let t = if denom > 0.0 {
            ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (dx, dy) = (wx - ex * t, wy - ey * t);
        min_d2 = min_d2.min(dx * dx + dy * dy);
        if (py >= ay) == (py < by) && ((py >= ay) == (ex * wy > ey * wx)) {
            sign = -sign;
        }
        j = i;
    }
    sign * min_d2.sqrt()
}

fn rasterize_ripple(buf: &mut [u8], rgb: (f32, f32, f32), t: f32) {
    let (ease, fade) = (1.0 - (1.0 - t).powi(3), (1.0 - t).powf(1.5));
    let (outer_r, outer_w, inner_r) = (7.0 + 48.0 * ease, 2.8 - 1.2 * t, 10.0 + 6.0 * ease);
    let (center, size) = (RIPPLE_SIZE as f32 * 0.5, RIPPLE_SIZE as usize);
    for y in 0..size {
        let dy = y as f32 + 0.5 - center;
        for x in 0..size {
            let dist = ((x as f32 + 0.5 - center).powi(2) + dy * dy).sqrt();
            let outer = (1.0 - ((dist - outer_r).abs() / outer_w).clamp(0.0, 1.0)).powi(2) * 0.92;
            let inner = (1.0 - ((dist - inner_r).abs() / 2.2).clamp(0.0, 1.0)) * 0.55;
            let glow = if dist < outer_r {
                (1.0 - dist / outer_r) * 0.14
            } else {
                0.0
            };
            let alpha = ((outer + inner + glow) * fade).min(0.95);
            let idx = (y * size + x) * 4;
            let px = if alpha > 0.004 {
                premul(rgb.0, rgb.1, rgb.2, alpha)
            } else {
                [0; 4]
            };
            buf[idx..idx + 4].copy_from_slice(&px);
        }
    }
}
