//! Reading the screen: render what is on it, read the pixels back, and
//! encode them as a PNG.

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{Bind, ExportMem, ImportAll, Renderer, Texture};
use smithay::desktop::space::render_output;
use smithay::desktop::{Space, Window};
use smithay::output::Output;
use smithay::utils::Rectangle;

use crate::backend::Backend;
use crate::state::{HEIGHT, State, WIDTH};

/// What shows where no app has drawn.
const BACKGROUND: [f32; 4] = [0.1, 0.1, 0.1, 1.0];

impl State {
    fn native_format(&self) -> (Fourcc, bool) {
        // Pixman targets Argb8888 (BGRA in memory); GLES reads Abgr8888 (RGBA) natively.
        match self.backend {
            Backend::Pixman { .. } => (Fourcc::Argb8888, true),
            Backend::Gles { .. } => (Fourcc::Abgr8888, false),
        }
    }

    /// The screen as it is now, as a PNG. Reuses the cached PNG when the
    /// rendered frame hasn't changed, and avoids intermediate 4 MB copies.
    pub fn screenshot(&mut self) -> Result<Vec<u8>, String> {
        self.render()?;
        if let Some((frame, png)) = &self.last_png
            && *frame == self.frame
        {
            return Ok(png.clone());
        }
        let (format, is_bgra) = self.native_format();
        let mut rgb = std::mem::take(&mut self.rgb_scratch);
        let encoded = self.with_pixels(format, |raw| encode_png(raw, is_bgra, &mut rgb))?;
        self.rgb_scratch = rgb;
        let png = encoded?;
        self.last_png = Some((self.frame, png.clone()));
        Ok(png)
    }

    /// Reads a `side`×`side` 8-bit RGBA patch directly from the framebuffer at
    /// `(left, top)` without encoding a full PNG.
    pub fn crop_rgba(&mut self, left: u32, top: u32, side: u32) -> Result<Vec<u8>, String> {
        let (w, h) = screen::SIZE;
        if side == 0 || side > w.max(h) {
            return Err(format!("invalid crop side {side}"));
        }
        let side_usize = side as usize;
        let out_bytes = side_usize
            .checked_mul(side_usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| format!("crop side {side} overflows buffer size"))?;
        self.render()?;
        let (format, is_bgra) = self.native_format();
        let (cw, ch) = (
            side.min(w.saturating_sub(left)),
            side.min(h.saturating_sub(top)),
        );
        let mut out = vec![0u8; out_bytes];
        if cw == 0 || ch == 0 {
            return Ok(out);
        }
        let region = Rectangle::new(
            (left as i32, top as i32).into(),
            (cw as i32, ch as i32).into(),
        );
        self.with_region_pixels(region, format, |raw| {
            let (row_bytes, stride) = ((cw as usize) * 4, side_usize * 4);
            for row in 0..ch as usize {
                let src = raw
                    .get(row * row_bytes..(row + 1) * row_bytes)
                    .ok_or_else(|| "crop readback truncated".to_owned())?;
                let dst = out
                    .get_mut(row * stride..row * stride + row_bytes)
                    .ok_or_else(|| "crop output bounds exceeded".to_owned())?;
                for (s, d) in src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<4>().0.iter_mut())
                {
                    *d = if is_bgra {
                        [s[2], s[1], s[0], 255]
                    } else {
                        [s[0], s[1], s[2], 255]
                    };
                }
            }
            Ok::<(), String>(())
        })??;
        Ok(out)
    }

    /// Draws what changed on the screen since the last render, and counts
    /// the renders that changed something in `self.frame`.
    pub fn render(&mut self) -> Result<(), String> {
        let State {
            backend,
            output,
            space,
            damage,
            ..
        } = self;
        let changed = match backend {
            Backend::Pixman { renderer, target } => {
                render_into(renderer, target, output, space, damage)?
            }
            Backend::Gles { gpus, node, target } => {
                let mut multi = gpus
                    .single_renderer(node)
                    .map_err(|e| format!("can't render: {e}"))?;
                let renderer: &mut GlesRenderer = multi.as_mut();
                render_into(renderer, target, output, space, damage)?
            }
        };
        if changed {
            self.frame += 1;
        }
        Ok(())
    }

    /// Passes the last render's pixels (top row first, in `format`) directly
    /// to `f` without copying into a temporary `Vec<u8>`.
    pub fn with_pixels<R>(
        &mut self,
        format: Fourcc,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, String> {
        let region = Rectangle::from_size((WIDTH, HEIGHT).into());
        self.with_region_pixels(region, format, f)
    }

    /// Passes a rectangular slice of the last render's pixels to `f`.
    pub fn with_region_pixels<R>(
        &mut self,
        region: Rectangle<i32, smithay::utils::Buffer>,
        format: Fourcc,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, String> {
        match &mut self.backend {
            Backend::Pixman { renderer, target } => read_back(renderer, target, region, format, f),
            Backend::Gles { gpus, node, target } => {
                let mut multi = gpus
                    .single_renderer(node)
                    .map_err(|e| format!("can't read the screen: {e}"))?;
                let renderer: &mut GlesRenderer = multi.as_mut();
                read_back(renderer, target, region, format, f)
            }
        }
    }
}

/// Renders `space` into `target`; whether anything changed.
fn render_into<R, T>(
    renderer: &mut R,
    target: &mut T,
    output: &Output,
    space: &Space<Window>,
    damage: &mut OutputDamageTracker,
) -> Result<bool, String>
where
    R: Renderer + ImportAll + Bind<T>,
    R::TextureId: Clone + Texture + 'static,
{
    let mut framebuffer = renderer
        .bind(target)
        .map_err(|e| format!("can't render: {e}"))?;
    let rendered = render_output::<_, WaylandSurfaceRenderElement<R>, _, _>(
        output,
        renderer,
        &mut framebuffer,
        1.0,
        // The target is kept between renders, so only what changed is redrawn.
        1,
        [space],
        &[],
        damage,
        BACKGROUND,
    )
    .map_err(|e| format!("can't render: {e:?}"))?;
    Ok(rendered.damage.is_some_and(|d| !d.is_empty()))
}

/// `target`'s pixels in `format`, top row first. GLES marks every read-back
/// flipped, but an offscreen target's rows come back top first, as pixman's
/// do (the tests check both).
fn read_back<R, T, Out>(
    renderer: &mut R,
    target: &mut T,
    region: Rectangle<i32, smithay::utils::Buffer>,
    format: Fourcc,
    f: impl FnOnce(&[u8]) -> Out,
) -> Result<Out, String>
where
    R: ExportMem + Bind<T>,
{
    let framebuffer = renderer
        .bind(target)
        .map_err(|e| format!("can't read the screen: {e}"))?;
    let mapping = renderer
        .copy_framebuffer(&framebuffer, region, format)
        .map_err(|e| format!("can't read the screen: {e}"))?;
    renderer
        .map_texture(&mapping)
        .map(f)
        .map_err(|e| format!("can't read the screen: {e}"))
}

/// Encodes a whole screen of 4-byte pixels as an RGB PNG: the screen is opaque,
/// so alpha would only add bytes.
fn encode_png(raw: &[u8], is_bgra: bool, rgb: &mut Vec<u8>) -> Result<Vec<u8>, String> {
    let (width, height) = screen::SIZE;
    let pixels = (width * height) as usize;
    let slice = raw
        .get(..pixels * 4)
        .ok_or_else(|| format!("read {} bytes of the screen, not {}", raw.len(), pixels * 4))?;
    rgb.clear();
    rgb.reserve(pixels * 3);
    if is_bgra {
        for &[b, g, r, _] in slice.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[r, g, b]);
        }
    } else {
        for &[r, g, b, _] in slice.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[r, g, b]);
        }
    }
    let mut png = Vec::with_capacity(256 * 1024);
    let mut encoder = png::Encoder::new(&mut png, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::FilterType::Sub);
    encoder.set_adaptive_filter(png::AdaptiveFilterType::NonAdaptive);
    let mut writer = encoder
        .write_header()
        .map_err(|e| format!("can't encode the screenshot: {e}"))?;
    writer
        .write_image_data(rgb)
        .map_err(|e| format!("can't encode the screenshot: {e}"))?;
    writer
        .finish()
        .map_err(|e| format!("can't encode the screenshot: {e}"))?;
    Ok(png)
}
