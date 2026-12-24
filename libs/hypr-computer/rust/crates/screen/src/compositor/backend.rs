//! What renders the screen, and the picture it renders into. The picture is
//! kept between renders, so a render redraws only what changed.
//!
//! `HYPR_COMPUTER_RENDERER` picks the renderer when the screen starts:
//! `pixman` renders in software; `gles` with OpenGL ES on the render node,
//! and the screen doesn't start if it can't; `auto` (or unset, or empty)
//! with GLES if it can (it sets up and renders and reads back a test
//! frame), else in software. The render node is
//! `HYPR_COMPUTER_RENDER_NODE`, or else the first `/dev/dri/renderD*` by
//! name. Before it is ready, the screen says on stderr which renderer it
//! uses, and if that is pixman, why.

use std::error::Error;
use std::fs::{self, OpenOptions};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use screen::protocol::Renderer;
use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::drm::{DrmDeviceFd, DrmNode};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::multigpu::GpuManager;
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::backend::renderer::{Bind, ExportMem, Frame, Offscreen, Renderer as _};
use smithay::reexports::pixman;
use smithay::utils::{DeviceFd, Rectangle, Transform};

use crate::state::{HEIGHT, WIDTH};

const RENDERER: &str = "HYPR_COMPUTER_RENDERER";
const RENDER_NODE: &str = "HYPR_COMPUTER_RENDER_NODE";

/// The GPU as Smithay's multi-GPU manager holds it, with one node. Its
/// `add_node` makes the EGL display, so the `unsafe` that needs stays in
/// Smithay.
pub type Gpus = GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>;

pub enum Backend {
    /// In software, on the CPU.
    Pixman {
        renderer: PixmanRenderer,
        target: pixman::Image<'static, 'static>,
    },
    /// With OpenGL ES on a render node. The renderer lives in `gpus`, which
    /// lends it out for each use (`single_renderer`).
    Gles {
        gpus: Gpus,
        node: DrmNode,
        target: GlesTexture,
    },
}

impl Backend {
    /// The backend `HYPR_COMPUTER_RENDERER` asks for; says which on stderr.
    pub fn from_env() -> Result<Backend, String> {
        let wanted = var(RENDERER);
        let node = var(RENDER_NODE)
            .map(PathBuf::from)
            .or_else(first_render_node);
        let (backend, why_not_gles) = match (wanted.as_deref(), node) {
            (Some("pixman"), _) => (Backend::pixman()?, format!("{RENDERER}=pixman")),
            (Some("gles"), None) => {
                return Err(format!(
                    "{RENDERER}=gles, but there is no render node in /dev/dri"
                ));
            }
            (Some("gles"), Some(node)) => {
                let backend = Backend::gles(&node)
                    .map_err(|e| format!("can't render with GLES on {}: {e}", node.display()))?;
                report_gles(&node);
                return Ok(backend);
            }
            (None | Some("auto"), None) => {
                (Backend::pixman()?, "no render node in /dev/dri".to_owned())
            }
            (None | Some("auto"), Some(node)) => match Backend::gles(&node) {
                Ok(backend) => {
                    report_gles(&node);
                    return Ok(backend);
                }
                Err(e) => (
                    Backend::pixman()?,
                    format!("GLES unusable on {}: {e}", node.display()),
                ),
            },
            (Some(other), _) => {
                return Err(format!(
                    "{RENDERER}={other} isn't a renderer: use auto, gles or pixman"
                ));
            }
        };
        eprintln!("hypr-computer-screen: renderer pixman ({why_not_gles})");
        Ok(backend)
    }

    fn pixman() -> Result<Backend, String> {
        let software = || -> Result<Backend, Box<dyn Error>> {
            let mut renderer = PixmanRenderer::new()?;
            let target = renderer.create_buffer(Fourcc::Argb8888, (WIDTH, HEIGHT).into())?;
            Ok(Backend::Pixman { renderer, target })
        };
        software().map_err(|e| format!("can't render in software: {e}"))
    }

    fn gles(path: &Path) -> Result<Backend, Box<dyn Error>> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
        let node = DrmNode::from_file(&fd)?;
        let mut api = GbmGlesBackend::default();
        api.add_node(node, GbmDevice::new(fd)?)?;
        let mut gpus = GpuManager::new(api)?;
        let target = {
            let mut multi = gpus.single_renderer(&node)?;
            let renderer: &mut GlesRenderer = multi.as_mut();
            probe(renderer)?;
            renderer.create_buffer(Fourcc::Abgr8888, (WIDTH, HEIGHT).into())?
        };
        Ok(Backend::Gles { gpus, node, target })
    }

    /// What the screen renders with.
    pub fn renderer(&self) -> Renderer {
        match self {
            Backend::Pixman { .. } => Renderer::Pixman,
            Backend::Gles { .. } => Renderer::Gles,
        }
    }
}

/// Renders a tiny red frame and reads it back as the live view does
/// (Argb8888): a node can set up GLES and still not render or read back.
fn probe(renderer: &mut GlesRenderer) -> Result<(), Box<dyn Error>> {
    let size = (4, 4);
    let mut buffer: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, size.into())?;
    let mut framebuffer = renderer.bind(&mut buffer)?;
    let mut frame = renderer.render(&mut framebuffer, size.into(), Transform::Normal)?;
    frame.clear(
        [1.0, 0.0, 0.0, 1.0].into(),
        &[Rectangle::from_size(size.into())],
    )?;
    let sync = frame.finish()?;
    renderer.wait(&sync)?;
    let mapping = renderer.copy_framebuffer(
        &framebuffer,
        Rectangle::from_size(size.into()),
        Fourcc::Argb8888,
    )?;
    let pixels = renderer.map_texture(&mapping)?;
    // Argb8888 is B, G, R, A in memory.
    if pixels.len() != 4 * 4 * 4
        || pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| *px != [0, 0, 0xff, 0xff])
    {
        return Err("a test frame read back wrong".into());
    }
    Ok(())
}

fn report_gles(node: &Path) {
    eprintln!("hypr-computer-screen: renderer gles on {}", node.display());
}

/// The variable `name`, unless it is unset or empty.
fn var(name: &str) -> Option<String> {
    std::env::var_os(name)
        .map(|v| v.to_string_lossy().into_owned())
        .filter(|v| !v.is_empty())
}

/// The first `/dev/dri/renderD*` by name.
fn first_render_node() -> Option<PathBuf> {
    fs::read_dir("/dev/dri")
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
        .map(|e| e.path())
        .min()
}
