//! `--dmabuf NODE`: the window's pictures in GPU buffers, shared with the
//! screen over linux-dmabuf, as a GPU-accelerated app shares them: allocated
//! with GBM on the render node NODE, filled through a CPU mapping (so the
//! colours are exact), and attached as `zwp_linux_dmabuf_v1` buffers.

use std::error::Error;
use std::fs::OpenOptions;
use std::os::fd::AsFd;
use std::path::Path;

use gbm::{BufferObject, BufferObjectFlags, Format, Modifier};
use serde_json::json;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_surface;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};

use crate::App;

/// XRGB8888, as linux-dmabuf names formats (DRM fourcc).
const XRGB8888: u32 = Format::Xrgb8888 as u32;

pub struct Dmabuf {
    global: zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    gbm: gbm::Device<std::fs::File>,
    /// The modifiers the screen takes XRGB8888 with.
    pub modifiers: Vec<u64>,
    /// Every buffer attached so far: kept while the screen may read it.
    buffers: Vec<BufferObject<()>>,
}

impl Dmabuf {
    /// Binds linux-dmabuf, if the screen offers it, and opens `node`.
    /// `Ok(None)` if the screen doesn't offer it.
    pub fn bind(
        globals: &GlobalList,
        qh: &QueueHandle<App>,
        node: &Path,
    ) -> Result<Option<Dmabuf>, Box<dyn Error>> {
        // Version 3 sends the formats and modifiers as events on bind.
        let Ok(global) = globals.bind(qh, 3..=3, ()) else {
            return Ok(None);
        };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(node)
            .map_err(|e| format!("can't open the render node {}: {e}", node.display()))?;
        let gbm =
            gbm::Device::new(file).map_err(|e| format!("no GBM on {}: {e}", node.display()))?;
        Ok(Some(Dmabuf {
            global,
            gbm,
            modifiers: Vec::new(),
            buffers: Vec::new(),
        }))
    }

    /// Paints `surface`, `width` by `height`, in a new GPU buffer: its top
    /// half `top`, its bottom half `bottom`. Returns the buffer's modifier.
    pub fn paint(
        &mut self,
        surface: &wl_surface::WlSurface,
        (width, height): (i32, i32),
        top: [u8; 3],
        bottom: [u8; 3],
        qh: &QueueHandle<App>,
    ) -> Result<u64, Box<dyn Error>> {
        let (w, h) = (u32::try_from(width)?, u32::try_from(height)?);
        let explicit: Vec<Modifier> = self
            .modifiers
            .iter()
            .copied()
            .map(Modifier::from)
            .filter(|m| *m != Modifier::Invalid)
            .collect();
        let mut bo: BufferObject<()> = if explicit.is_empty() {
            self.gbm.create_buffer_object(
                w,
                h,
                Format::Xrgb8888,
                BufferObjectFlags::LINEAR | BufferObjectFlags::RENDERING,
            )?
        } else {
            self.gbm.create_buffer_object_with_modifiers2(
                w,
                h,
                Format::Xrgb8888,
                explicit.into_iter(),
                BufferObjectFlags::RENDERING,
            )?
        };
        bo.map_mut(0, 0, w, h, |map| {
            let stride = map.stride() as usize;
            let pixels = map.buffer_mut();
            for y in 0..h as usize {
                let [r, g, b] = if y < h as usize / 2 { top } else { bottom };
                let row = &mut pixels[y * stride..y * stride + w as usize * 4];
                for px in row.as_chunks_mut::<4>().0 {
                    px.copy_from_slice(&[b, g, r, 0xff]); // XRGB8888, little-endian
                }
            }
        })?;
        let modifier: u64 = bo.modifier().into();
        let params = self.global.create_params(qh, ());
        for plane in 0..bo.plane_count() {
            let plane = i32::try_from(plane)?;
            let fd = bo.fd_for_plane(plane)?;
            params.add(
                fd.as_fd(),
                u32::try_from(plane)?,
                bo.offset(plane),
                bo.stride_for_plane(plane),
                (modifier >> 32) as u32,
                (modifier & 0xffff_ffff) as u32,
            );
        }
        let buffer = params.create_immed(
            width,
            height,
            XRGB8888,
            zwp_linux_buffer_params_v1::Flags::empty(),
            qh,
            (),
        );
        params.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, width, height);
        surface.commit();
        self.buffers.push(bo);
        Ok(modifier)
    }
}

impl Dispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_linux_dmabuf_v1::Event::Modifier {
            format,
            modifier_hi,
            modifier_lo,
        } = event
            && format == XRGB8888
            && let Some(dmabuf) = &mut app.dmabuf
        {
            dmabuf
                .modifiers
                .push((u64::from(modifier_hi) << 32) | u64::from(modifier_lo));
        }
    }
}

impl Dispatch<zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_linux_buffer_params_v1::Event::Failed = event {
            app.note(&json!({"event": "dmabuf-failed"}));
            eprintln!("hc-test-app: the screen refused a dmabuf buffer");
            std::process::exit(1);
        }
    }
}
