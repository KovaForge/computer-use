//! The app's one window, and painting it.

use std::error::Error;
use std::io::Write;
use std::os::fd::AsFd;

use wayland_client::globals::{GlobalList, GlobalListContents};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_region, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::App;

pub struct Window {
    pub surface: wl_surface::WlSurface,
    pub compositor: wl_compositor::WlCompositor,
    pub wm: xdg_wm_base::XdgWmBase,
    pub shm: wl_shm::WlShm,
    /// Its xdg-shell roles, once it is open.
    pub xdg: Option<(xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel)>,
    /// The size the screen asked for, once it did.
    size: Option<(i32, i32)>,
    configured: bool,
}

impl Window {
    pub fn new(globals: &GlobalList, qh: &QueueHandle<App>) -> Result<Window, Box<dyn Error>> {
        let compositor: wl_compositor::WlCompositor = globals.bind(qh, 4..=6, ())?;
        let shm: wl_shm::WlShm = globals.bind(qh, 1..=1, ())?;
        let wm: xdg_wm_base::XdgWmBase = globals.bind(qh, 1..=6, ())?;
        let surface = compositor.create_surface(qh, ());
        Ok(Window {
            surface,
            compositor,
            wm,
            shm,
            xdg: None,
            size: None,
            configured: false,
        })
    }

    /// Makes the surface a window, which the screen shows.
    /// With `app_id`, the window has that app id.
    pub fn open(&mut self, qh: &QueueHandle<App>, app_id: Option<String>) {
        let xdg = self.wm.get_xdg_surface(&self.surface, qh, ());
        let toplevel = xdg.get_toplevel(qh, ());
        toplevel.set_title("test app".to_owned());
        if let Some(id) = app_id {
            toplevel.set_app_id(id);
        }
        self.surface.commit();
        self.xdg = Some((xdg, toplevel));
    }

    /// The size the screen asked for, once it did.
    pub fn size(&self) -> Option<(i32, i32)> {
        self.size
    }

    /// Gives the open window app id `id`.
    pub fn set_app_id(&self, id: String) {
        if let Some((_, toplevel)) = &self.xdg {
            toplevel.set_app_id(id);
        }
    }

    /// Gives the window an opaque region holding a -1x-1 rectangle, added and
    /// then subtracted, as mpv does. It takes effect with the next commit.
    pub fn bad_region(&self, qh: &QueueHandle<App>) {
        let region = self.compositor.create_region(qh, ());
        region.add(0, 0, -1, -1);
        region.subtract(0, 0, -1, -1);
        self.surface.set_opaque_region(Some(&region));
        region.destroy();
    }

    pub fn configured(&self) -> bool {
        self.configured
    }

    /// Paints the window's top half `top` and its bottom half `bottom`.
    pub fn paint(
        &self,
        qh: &QueueHandle<App>,
        top: [u8; 3],
        bottom: [u8; 3],
    ) -> Result<(), Box<dyn Error>> {
        let size = self.size.ok_or("the screen gave no size")?;
        paint(&self.shm, &self.surface, size, top, bottom, qh)
    }
}

/// Paints `surface`, `width` by `height`: its top half `top`, its bottom half
/// `bottom`.
pub fn paint(
    shm: &wl_shm::WlShm,
    surface: &wl_surface::WlSurface,
    (width, height): (i32, i32),
    top: [u8; 3],
    bottom: [u8; 3],
    qh: &QueueHandle<App>,
) -> Result<(), Box<dyn Error>> {
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        let [r, g, b] = if y < height / 2 { top } else { bottom };
        for _ in 0..width {
            pixels.extend([b, g, r, 0xff]); // XRGB8888, little-endian
        }
    }
    let mut file = tempfile::tempfile()?;
    file.write_all(&pixels)?;
    let pool = shm.create_pool(file.as_fd(), i32::try_from(pixels.len())?, qh, ());
    let buffer = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wl_shm::Format::Xrgb8888,
        qh,
        (),
    );
    pool.destroy();
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, width, height);
    surface.commit();
    Ok(())
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for App {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for App {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for App {
    fn event(
        app: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            app.window.configured = true;
            app.dirty = true;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for App {
    fn event(
        app: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event
            && width > 0
            && height > 0
        {
            app.window.size = Some((width, height));
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for App {
    fn event(
        _: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            buffer.destroy();
        }
    }
}

delegate_noop!(App: wl_compositor::WlCompositor);
delegate_noop!(App: wl_region::WlRegion);
delegate_noop!(App: ignore wl_surface::WlSurface);
delegate_noop!(App: ignore wl_shm::WlShm);
delegate_noop!(App: wl_shm_pool::WlShmPool);
