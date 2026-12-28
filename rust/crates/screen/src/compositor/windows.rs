//! The window policy: one app on the screen at a time, at the screen's full
//! size, with no decorations. A new window is shown at once; when the shown
//! one closes, the newest of the others comes back. An app may bring one of
//! its windows back to the front (`activation.rs`).

use serde_json::json;
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::desktop::Window;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData};

use crate::state::{HEIGHT, State, WIDTH};

/// Stable monotonic id stored in each `Window`'s `user_data()`.
#[derive(Clone, Copy)]
struct WindowId(u64);

fn window_id(window: &Window) -> u64 {
    window.user_data().get::<WindowId>().map_or(0, |id| id.0)
}

impl State {
    pub fn add_window(&mut self, toplevel: ToplevelSurface) {
        let has_parent = toplevel.parent().is_some();
        toplevel.with_pending_state(|state| {
            if has_parent {
                state.bounds = Some((WIDTH, HEIGHT).into());
            } else {
                state.size = Some((WIDTH, HEIGHT).into());
                for s in [
                    xdg_toplevel::State::Maximized,
                    xdg_toplevel::State::TiledLeft,
                    xdg_toplevel::State::TiledRight,
                    xdg_toplevel::State::TiledTop,
                    xdg_toplevel::State::TiledBottom,
                ] {
                    state.states.set(s);
                }
            }
        });
        let id = self.next_window_id;
        self.next_window_id += 1;
        let window = Window::new_wayland_window(toplevel);
        let _ = window.user_data().insert_if_missing(|| WindowId(id));
        self.windows.push(window.clone());
        self.show(window);
    }

    pub fn remove_window(&mut self, toplevel: &ToplevelSurface) {
        let Some(index) = self
            .windows
            .iter()
            .position(|w| w.toplevel() == Some(toplevel))
        else {
            return;
        };
        let window = self.windows.remove(index);
        self.space.unmap_elem(&window);
        if self.shown.as_ref() == Some(&window) {
            self.shown = None;
            match self.windows.last().cloned() {
                Some(next) => self.show(next),
                None => self.focus_shown(),
            }
        } else if let Some(front) = self.shown.clone() {
            self.sync_stack(&front, false);
        }
        self.dirty = true;
    }

    /// Counts `surface`'s window once it has a picture, and keeps modal or
    /// floating dialogs centered above their parent window once sized.
    pub fn note_drawn(&mut self, surface: &WlSurface) {
        struct Drawn;
        let has_picture = with_renderer_surface_state(surface, |s| s.buffer().is_some());
        if has_picture == Some(true)
            && self.window_for(surface).is_some_and(|w| {
                !self.is_splash_window(w) && w.user_data().insert_if_missing(|| Drawn)
            })
        {
            self.windows_drawn += 1;
        }
        if has_picture == Some(true)
            && let Some(front) = self.shown.clone()
            && front.toplevel().is_some_and(|t| t.wl_surface() == surface)
        {
            self.sync_stack(&front, false);
        }
    }

    /// Whether `window` looks like a transient startup splash surface (such as
    /// LibreOffice's borderless splash) rather than the app's main window.
    fn is_splash_window(&self, window: &Window) -> bool {
        let Some(toplevel) = window.toplevel() else {
            return false;
        };
        if toplevel.parent().is_some() {
            return false;
        }
        let size = window.geometry().size;
        if size.w <= 0 || size.h <= 0 {
            return false;
        }
        let area = i64::from(size.w) * i64::from(size.h);
        let screen_area = i64::from(WIDTH) * i64::from(HEIGHT);
        if area * 2 >= screen_area {
            return false;
        }
        let (app_id, title) = with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|data| data.lock().ok())
                .map(|data| (data.app_id.clone(), data.title.clone()))
                .unwrap_or_default()
        });
        let app_id_lc = app_id.unwrap_or_default().to_lowercase();
        let title_lc = title.unwrap_or_default().to_lowercase();
        if app_id_lc.contains("splash") || title_lc.contains("splash") {
            return true;
        }
        let proc_name = toplevel
            .wl_surface()
            .client()
            .and_then(|c| c.get_credentials(&self.display).ok())
            .and_then(|cred| std::fs::read_to_string(format!("/proc/{}/comm", cred.pid)).ok())
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_default();
        if proc_name == "oosplash" {
            return true;
        }
        let is_libreoffice = proc_name == "soffice.bin"
            || proc_name == "libreoffice"
            || app_id_lc.starts_with("libreoffice")
            || app_id_lc.starts_with("soffice");
        is_libreoffice && is_libreoffice_splash_title(&title_lc)
    }

    /// Every window's id, app id, title, front flag and pid, oldest first, as JSON.
    pub fn window_list(&self) -> Vec<u8> {
        let list: Vec<_> = self
            .windows
            .iter()
            .filter_map(|window| {
                let toplevel = window.toplevel()?;
                let (app_id, title) = with_states(toplevel.wl_surface(), |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|data| data.lock().ok())
                        .map(|data| (data.app_id.clone(), data.title.clone()))
                        .unwrap_or_default()
                });
                Some(json!({
                    "id": window_id(window),
                    "app_id": app_id.unwrap_or_default(),
                    "title": title.unwrap_or_default(),
                    "front": self.shown.as_ref() == Some(window),
                    "pid": self.toplevel_pid(toplevel),
                }))
            })
            .collect();
        serde_json::to_vec(&list).unwrap_or_default()
    }

    /// Brings the open window with `id` to the front and gives it focus.
    pub fn focus_window(&mut self, id: u64) -> Result<(), String> {
        let Some(pos) = self.windows.iter().position(|w| window_id(w) == id) else {
            return Err(format!("no open window with id {id}"));
        };
        let window = self.windows.remove(pos);
        self.windows.push(window.clone());
        self.show(window);
        self.space.refresh();
        self.sync_text_input_focus();
        Ok(())
    }

    fn toplevel_pid(&self, toplevel: &ToplevelSurface) -> Option<u32> {
        let client = toplevel.wl_surface().client()?;
        let credentials = client.get_credentials(&self.display).ok()?;
        u32::try_from(credentials.pid).ok()
    }

    /// The process id of the app whose window is on the screen.
    pub fn front_pid(&self) -> Option<u32> {
        let toplevel = self.shown.as_ref()?.toplevel()?;
        self.toplevel_pid(toplevel)
    }

    /// The window whose main surface is `surface`.
    pub fn window_for(&self, surface: &WlSurface) -> Option<&Window> {
        self.windows
            .iter()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
    }

    /// The window `window` names as its `xdg_toplevel` parent, if mapped here.
    fn parent_window(&self, window: &Window) -> Option<Window> {
        let parent = window.toplevel()?.parent()?;
        self.window_for(&parent).cloned()
    }

    /// Bottom-to-top windows to keep mapped in `space` when `front` is active:
    /// full-screen peers stay alone, while modal (`parent`) or smaller floating
    /// dialogs stay centered above their parent / previous window.
    fn mapped_stack(&self, front: &Window) -> Vec<(Window, (i32, i32))> {
        let mut underlays = Vec::new();
        if self.parent_window(front).is_some() {
            let mut cursor = front.clone();
            while underlays.len() < 8
                && let Some(parent) = self.parent_window(&cursor)
                && parent != *front
                && !underlays.contains(&parent)
            {
                underlays.push(parent.clone());
                cursor = parent;
            }
            underlays.reverse();
        } else if is_floating_dialog(front)
            && let Some(prev) = self.windows.iter().rev().find(|w| *w != front).cloned()
        {
            underlays.push(prev);
        }
        let mut stack = Vec::with_capacity(underlays.len() + 1);
        for w in underlays {
            let loc = centered_if_smaller(&w);
            stack.push((w, loc));
        }
        let front_loc = if !stack.is_empty() || is_floating_dialog(front) {
            centered_if_smaller(front)
        } else {
            (0, 0)
        };
        stack.push((front.clone(), front_loc));
        stack
    }

    /// Reconciles `self.space` with `mapped_stack(front)`, raising `front` on top
    /// and unmapping any non-ancestor windows.
    fn sync_stack(&mut self, front: &Window, force: bool) {
        let stack = self.mapped_stack(front);
        let already_matches = !force
            && self.space.elements().count() == stack.len()
            && self
                .space
                .elements()
                .zip(&stack)
                .all(|(mapped, (want, loc))| {
                    mapped == want && self.space.element_location(mapped) == Some((*loc).into())
                });
        if already_matches {
            return;
        }
        let stale: Vec<Window> = self
            .space
            .elements()
            .filter(|mapped| !stack.iter().any(|(want, _)| want == *mapped))
            .cloned()
            .collect();
        for w in stale {
            self.space.unmap_elem(&w);
            set_activated(&w, false);
        }
        for (i, (w, loc)) in stack.iter().enumerate() {
            self.space.map_element(w.clone(), *loc, true);
            let is_front = i + 1 == stack.len();
            if force || is_front {
                set_activated(w, is_front);
            }
        }
        self.dirty = true;
    }

    /// Puts `window` on the screen, keeping any parent window mapped underneath
    /// when `window` is a modal or floating dialog.
    pub fn show(&mut self, window: Window) {
        if let Some(old) = self.shown.take()
            && old != window
        {
            set_activated(&old, false);
        }
        self.sync_stack(&window, true);
        self.shown = Some(window);
        self.focus_shown();
        self.dirty = true;
    }
}

/// Whether `title_lc` (lowercased) matches LibreOffice's startup splash window
/// rather than a named dialog (like Document Recovery) or main window.
fn is_libreoffice_splash_title(title_lc: &str) -> bool {
    if title_lc.is_empty() || title_lc == "libreoffice" || title_lc == "soffice" {
        return true;
    }
    title_lc.strip_prefix("libreoffice ").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.' || c == ' ')
    })
}

/// Whether `window` has drawn a surface noticeably smaller than the screen
/// (ignoring small terminal cell-rounding margins).
fn is_floating_dialog(window: &Window) -> bool {
    let size = window.geometry().size;
    size.w > 0 && size.h > 0 && (size.w <= WIDTH - 64 || size.h <= HEIGHT - 64)
}

/// Centers `window` on the screen if its geometry is smaller than the screen.
fn centered_if_smaller(window: &Window) -> (i32, i32) {
    let size = window.geometry().size;
    if size.w > 0 && size.h > 0 && (size.w < WIDTH || size.h < HEIGHT) {
        (
            ((WIDTH - size.w) / 2).max(0),
            ((HEIGHT - size.h) / 2).max(0),
        )
    } else {
        (0, 0)
    }
}

/// Tells the app whether its window is the one on the screen.
fn set_activated(window: &Window, activated: bool) {
    window.set_activated(activated);
    if let Some(toplevel) = window.toplevel()
        && toplevel.is_initial_configure_sent()
    {
        toplevel.send_pending_configure();
    }
}
