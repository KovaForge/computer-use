//! linux-dmabuf: apps hand the screen GPU buffers, as GPU-accelerated apps
//! (Chromium among them) do, instead of copying their pictures through
//! shared memory. Offered only on GLES: on the node it renders on, with the
//! formats and modifiers it can import.

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::ImportDma;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::delegate_dmabuf;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{
    BufferAssignment, SurfaceAttributes, TraversalAction, with_surface_tree_upward,
};
use smithay::wayland::dmabuf::{
    DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier, get_dmabuf,
};

use crate::backend::Backend;
use crate::state::State;

impl State {
    /// Offers linux-dmabuf, if the screen renders with GLES.
    pub fn offer_dmabuf(&mut self) -> Result<(), String> {
        let Backend::Gles { gpus, node, .. } = &mut self.backend else {
            return Ok(());
        };
        let formats = {
            let mut multi = gpus
                .single_renderer(node)
                .map_err(|e| format!("can't offer linux-dmabuf: {e}"))?;
            let renderer: &mut GlesRenderer = multi.as_mut();
            renderer.dmabuf_formats()
        };
        let feedback = DmabufFeedbackBuilder::new(node.dev_id(), formats)
            .build()
            .map_err(|e| format!("can't offer linux-dmabuf: {e}"))?;
        self.dmabuf_state
            .create_global_with_default_feedback::<State>(&self.display, &feedback);
        Ok(())
    }
}

/// Whether committing `surface` gives it, or a subsurface it applies, a new
/// dmabuf buffer.
pub fn attaches_dmabuf(surface: &WlSurface) -> bool {
    let mut found = false;
    with_surface_tree_upward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, states, _| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            found |= matches!(
                &attributes.current().buffer,
                Some(BufferAssignment::NewBuffer(buffer)) if get_dmabuf(buffer).is_ok()
            );
        },
        |_, _, _| true,
    );
    found
}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        let imported = match &mut self.backend {
            Backend::Gles { gpus, node, .. } => {
                gpus.single_renderer(node).is_ok_and(|mut multi| {
                    let renderer: &mut GlesRenderer = multi.as_mut();
                    renderer.import_dmabuf(&dmabuf, None).is_ok()
                })
            }
            Backend::Pixman { .. } => false,
        };
        if imported {
            // Fails only if the app is gone.
            let _ = notifier.successful::<State>();
        } else {
            notifier.failed();
        }
    }
}

delegate_dmabuf!(State);
