//! Wayland text-input (v3 and v1) so the compositor itself can act as an input
//! method and deliver arbitrary UTF-8 strings — including SMP emoji (`> U+FFFF`)
//! that XKB key events cannot carry through 16-bit toolkits like Chromium.
//!
//! Apps that do not enable text-input fall back transparently to XKB key events.

use smithay::reexports::wayland_protocols::wp::text_input::zv1::server::{
    zwp_text_input_manager_v1::{self, ZwpTextInputManagerV1},
    zwp_text_input_v1::{self, ZwpTextInputV1},
};
use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::{
    zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};

use crate::state::State;

/// Maximum UTF-8 bytes per `commit_string` event, well below Wayland's 4096-byte
/// wire message limit.
const MAX_COMMIT_BYTES: usize = 2000;

/// Compositor-side state for both `zwp_text_input_v3` and `zwp_text_input_v1`.
pub struct TextInputState {
    _v3_global: GlobalId,
    _v1_global: GlobalId,
    focused: Option<WlSurface>,
    v3: Vec<V3Instance>,
    v1: Vec<V1Instance>,
}

struct V3Instance {
    resource: ZwpTextInputV3,
    serial: u32,
    pending_enable: Option<bool>,
    enabled: bool,
}

struct V1Instance {
    resource: ZwpTextInputV1,
    serial: u32,
    active_surface: Option<WlSurface>,
}

impl TextInputState {
    pub fn new(display: &DisplayHandle) -> Self {
        let v3_global = display.create_global::<State, ZwpTextInputManagerV3, ()>(1, ());
        let v1_global = display.create_global::<State, ZwpTextInputManagerV1, ()>(1, ());
        Self {
            _v3_global: v3_global,
            _v1_global: v1_global,
            focused: None,
            v3: Vec::new(),
            v1: Vec::new(),
        }
    }

    /// Keeps text-input focus in lockstep with `wl_keyboard` focus.
    pub fn sync_focus(&mut self, surface: Option<WlSurface>) {
        if self.focused == surface {
            return;
        }
        if let Some(old) = self.focused.take() {
            let old_id = old.id();
            let alive = old.is_alive();
            for inst in &mut self.v3 {
                if inst.resource.is_alive() && inst.resource.id().same_client_as(&old_id) {
                    if alive {
                        inst.resource.leave(&old);
                    }
                    inst.enabled = false;
                    inst.pending_enable = None;
                }
            }
            for inst in &mut self.v1 {
                if inst.active_surface.as_ref() == Some(&old) {
                    if inst.resource.is_alive() {
                        inst.resource.leave();
                    }
                    inst.active_surface = None;
                }
            }
        }
        if let Some(new_surface) = surface {
            let new_id = new_surface.id();
            for inst in &mut self.v3 {
                if inst.resource.is_alive() && inst.resource.id().same_client_as(&new_id) {
                    inst.resource.enter(&new_surface);
                }
            }
            self.focused = Some(new_surface);
        }
    }

    /// Whether the currently focused surface has an active text-input object.
    pub fn is_active(&self) -> bool {
        let Some(focused) = self.focused.as_ref().filter(|s| s.is_alive()) else {
            return false;
        };
        let focused_id = focused.id();
        self.v3.iter().any(|i| {
            i.enabled && i.resource.is_alive() && i.resource.id().same_client_as(&focused_id)
        }) || self
            .v1
            .iter()
            .any(|i| i.resource.is_alive() && i.active_surface.as_ref() == Some(focused))
    }

    /// Delivers `text` via an enabled text-input object for the focused surface.
    /// Returns `true` if a text-input object accepted it, `false` if the caller
    /// must fall back to XKB key events.
    pub fn commit_text(&self, text: &str) -> bool {
        let Some(focused) = self.focused.as_ref().filter(|s| s.is_alive()) else {
            return false;
        };
        let focused_id = focused.id();

        if let Some(inst) = self.v3.iter().find(|i| {
            i.enabled && i.resource.is_alive() && i.resource.id().same_client_as(&focused_id)
        }) {
            for chunk in utf8_chunks(text) {
                inst.resource.commit_string(Some(chunk.to_owned()));
                inst.resource.done(inst.serial);
            }
            return true;
        }

        if let Some(inst) = self
            .v1
            .iter()
            .find(|i| i.resource.is_alive() && i.active_surface.as_ref() == Some(focused))
        {
            for chunk in utf8_chunks(text) {
                inst.resource.commit_string(inst.serial, chunk.to_owned());
            }
            return true;
        }

        false
    }
}

fn utf8_chunks(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        if text.len() <= MAX_COMMIT_BYTES {
            let chunk = text;
            text = "";
            return Some(chunk);
        }
        let mut split = MAX_COMMIT_BYTES;
        while split > 0 && !text.is_char_boundary(split) {
            split -= 1;
        }
        let (chunk, rest) = text.split_at(split);
        text = rest;
        Some(chunk)
    })
}

impl GlobalDispatch<ZwpTextInputManagerV3, ()> for State {
    fn bind(
        _state: &mut Self,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpTextInputManagerV3>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpTextInputManagerV3,
        request: zwp_text_input_manager_v3::Request,
        _data: &(),
        _display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_text_input_manager_v3::Request::GetTextInput { id, .. } = request {
            state.sync_text_input_focus();
            let resource = data_init.init(id, ());
            if let Some(focused) = state
                .text_input
                .focused
                .as_ref()
                .filter(|s| s.is_alive() && resource.id().same_client_as(&s.id()))
            {
                resource.enter(focused);
            }
            state.text_input.v3.push(V3Instance {
                resource,
                serial: 0,
                pending_enable: None,
                enabled: false,
            });
        }
    }
}

impl Dispatch<ZwpTextInputV3, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        _data: &(),
        _display: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, zwp_text_input_v3::Request::Destroy) {
            state.text_input.v3.retain(|i| i.resource != *resource);
            return;
        }
        let Some(inst) = state
            .text_input
            .v3
            .iter_mut()
            .find(|i| i.resource == *resource)
        else {
            return;
        };
        match request {
            zwp_text_input_v3::Request::Enable => {
                inst.pending_enable = Some(true);
            }
            zwp_text_input_v3::Request::Disable => {
                inst.pending_enable = Some(false);
            }
            zwp_text_input_v3::Request::Commit => {
                inst.serial = inst.serial.wrapping_add(1);
                if let Some(enable) = inst.pending_enable.take() {
                    let has_focus = state.text_input.focused.as_ref().is_some_and(|s| {
                        s.is_alive() && inst.resource.id().same_client_as(&s.id())
                    });
                    inst.enabled = enable && has_focus;
                }
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &ZwpTextInputV3, _data: &()) {
        state.text_input.v3.retain(|i| i.resource != *resource);
    }
}

impl GlobalDispatch<ZwpTextInputManagerV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpTextInputManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpTextInputManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpTextInputManagerV1,
        request: zwp_text_input_manager_v1::Request,
        _data: &(),
        _display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_text_input_manager_v1::Request::CreateTextInput { id } = request {
            let resource = data_init.init(id, ());
            state.text_input.v1.push(V1Instance {
                resource,
                serial: 0,
                active_surface: None,
            });
        }
    }
}

impl Dispatch<ZwpTextInputV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwpTextInputV1,
        request: zwp_text_input_v1::Request,
        _data: &(),
        _display: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, zwp_text_input_v1::Request::Activate { .. }) {
            state.sync_text_input_focus();
        }
        let Some(inst) = state
            .text_input
            .v1
            .iter_mut()
            .find(|i| i.resource == *resource)
        else {
            return;
        };
        match request {
            zwp_text_input_v1::Request::Activate { surface, .. } => {
                inst.active_surface = Some(surface.clone());
                inst.resource.enter(&surface);
            }
            zwp_text_input_v1::Request::Deactivate { .. } => {
                if inst.active_surface.take().is_some() {
                    inst.resource.leave();
                }
            }
            zwp_text_input_v1::Request::CommitState { serial } => {
                inst.serial = serial;
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &ZwpTextInputV1, _data: &()) {
        state.text_input.v1.retain(|i| i.resource != *resource);
    }
}
