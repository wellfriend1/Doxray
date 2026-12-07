// Wellfriend local changes (2026-10-07): native text receiving; see LOCAL_CHANGES.md.
/*!
A crate for rendering PDF files.

This crate allows you to render pages of a PDF file into bitmaps. It is supposed to be relatively
lightweight, since we do not have any dependencies on the GPU. All the rendering happens on the CPU.

The ultimate goal of this crate is to be a *feature-complete* and *performant* PDF rasterizer.
With that said, we are currently still very far away from reaching that goal: So far, no effort
has been put into performance optimizations, as we are still working on implementing missing features.
However, this crate is currently the most comprehensive and feature-complete
implementation of a PDF rasterizer in pure Rust. This claim is supported by the fact that we currently
include over 1000 PDF files in our regression test suite. The majority of those have been scraped
from the `pdf.js` and `PDFBOX` test suites and therefore represent a very large and diverse sample
of PDF files.

As mentioned, there are still some serious limitations, including lack of support for
encrypted/password-protected PDF files, blending and isolation, knockout groups as well as a range
of smaller features such as color key masking. But you should be able to render the vast majority
of PDF files without too many issues.

## Safety
This crate forbids unsafe code via a crate-level attribute.

## Examples
For usage examples, see the [example](https://github.com/LaurenzV/hayro/tree/master/hayro/examples) in
the GitHub repository.

## Cargo features
This crate has one optional feature:
- `embed-fonts`: See the description of [`hayro-interpret`](https://docs.rs/hayro-interpret/latest/hayro_interpret/#cargo-features) for more information.
*/

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use crate::renderer::Renderer;
use hayro_interpret::Device;
use hayro_interpret::FillRule;
use hayro_interpret::InterpreterCache;
use hayro_interpret::InterpreterSettings;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::util::{RectExt, TransformExt};
use hayro_interpret::{BlendMode, Context};
use hayro_interpret::{ClipPath, interpret_page};
use kurbo::{Affine, Rect, Shape};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::rc::Rc;

pub use hayro_interpret;
pub use hayro_interpret::hayro_syntax;
pub use vello_cpu;

use vello_cpu::color::AlphaColor;
use vello_cpu::color::Srgb;
use vello_cpu::color::palette::css::TRANSPARENT;
use vello_cpu::color::palette::css::WHITE;
use vello_cpu::{Level, Pixmap, RenderMode};

mod image_grid;
mod renderer;

/// A cache used by the renderer.
///
/// Ideally, such a cache should be constructed once per PDF and then reused across
/// multiple render invocations on the same document.
#[derive(Clone, Default)]
pub struct RenderCache<'a> {
    pub(crate) interpreter_cache: InterpreterCache<'a>,
    pub(crate) outline_cache: Rc<RefCell<HashMap<u128, Rc<kurbo::BezPath>>>>,
}

impl<'a> RenderCache<'a> {
    /// Create a new render cache.
    pub fn new() -> Self {
        Self {
            interpreter_cache: InterpreterCache::new(),
            outline_cache: Rc::new(RefCell::new(HashMap::new())),
        }
    }
}

/// Settings to apply during rendering.
#[derive(Clone, Copy)]
pub struct RenderSettings {
    /// How much the contents should be scaled into the x direction.
    pub x_scale: f32,
    /// How much the contents should be scaled into the y direction.
    pub y_scale: f32,
    /// The width of the viewport. If this is set to `None`, the width will be chosen
    /// automatically based on the scale factor and the dimensions of the PDF.
    pub width: Option<u16>,
    /// The height of the viewport. If this is set to `None`, the height will be chosen
    /// automatically based on the scale factor and the dimensions of the PDF.
    pub height: Option<u16>,
    /// The background color. Determines the color of the base
    /// rectangle during rendering to a pixmap.
    pub bg_color: AlphaColor<Srgb>,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            x_scale: 1.0,
            y_scale: 1.0,
            width: None,
            height: None,
            bg_color: TRANSPARENT,
        }
    }
}

/// Error returned by the caller-owned native text rasterizer.
#[derive(Clone, Debug)]
pub struct TextRasterError(
    /// Stable error code, without file or font bytes.
    pub &'static str,
);

/// Native bounded glyph execution supplied by the first-party worker.
pub trait TextRasterizer {
    /// Return a glyph mask and its original device placement, or refuse.
    fn rasterize(
        &self,
        glyph: &hayro_interpret::font::OutlineGlyph,
        transform: Affine,
        width: u16,
        height: u16,
    ) -> Result<(Pixmap, Affine), TextRasterError>;
}

/// Render the page with the given settings to a pixmap.
pub fn render<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
) -> Pixmap {
    render_impl(page, cache, interpreter_settings, render_settings, None).0
}

/// Render with a caller-owned native text rasterizer and original static paint
/// behavior. A glyph refusal aborts the page without an alternate font engine.
pub fn render_with_text_rasterizer<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    rasterizer: Rc<dyn TextRasterizer>,
) -> Result<Pixmap, TextRasterError> {
    let (pixmap, error) = render_impl(
        page,
        cache,
        interpreter_settings,
        render_settings,
        Some(rasterizer),
    );
    match error {
        Some(error) => Err(error),
        None => Ok(pixmap),
    }
}

/// Render one image object using the existing native image and mask painter.
/// The caller supplies bounded output dimensions and bitmap-space geometry.
/// A failed image decode returns an error instead of a blank successful bitmap.
pub fn render_isolated_image(
    image: hayro_interpret::Image<'_, '_>,
    transform: Affine,
    clips: &[ClipPath],
    width: u16,
    height: u16,
    rasterizer: Rc<dyn TextRasterizer>,
) -> Result<Pixmap, TextRasterError> {
    if width == 0
        || height == 0
        || width > 16384
        || height > 16384
        || u64::from(width) * u64::from(height) > 40_000_000
        || !transform.as_coeffs().iter().all(|v| v.is_finite())
    {
        return Err(TextRasterError("image-object-geometry"));
    }
    let cache = RenderCache::new();
    let settings = vello_cpu::RenderSettings {
        level: Level::new(),
        num_threads: 0,
        render_mode: RenderMode::OptimizeSpeed,
    };
    let mut device = Renderer::new(width, height, settings, &cache);
    device.native_text = Some(rasterizer);
    for clip in clips {
        device.push_clip_path(clip);
    }
    if !device.draw_image_object(image.into_object_rendering(), transform) {
        return Err(TextRasterError("image-object-decode"));
    }
    for _ in clips {
        device.pop_clip_path();
    }
    if let Some(error) = device.text_failure.borrow().clone() {
        return Err(error);
    }
    let mut pixmap = Pixmap::new(width, height);
    let mut resources = vello_cpu::Resources::default();
    device.ctx.render_to_pixmap(&mut resources, &mut pixmap);
    Ok(pixmap)
}

fn render_impl<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    rasterizer: Option<Rc<dyn TextRasterizer>>,
) -> (Pixmap, Option<TextRasterError>) {
    let (x_scale, y_scale) = (render_settings.x_scale, render_settings.y_scale);
    let (width, height) = page.render_dimensions();
    let (scaled_width, scaled_height) = ((width * x_scale) as f64, (height * y_scale) as f64);
    let (pix_width, pix_height) = (
        render_settings.width.unwrap_or(scaled_width.floor() as u16),
        render_settings
            .height
            .unwrap_or(scaled_height.floor() as u16),
    );
    // The original native-profile oracle maps the page to its integer bitmap
    // dimensions. Nominal DPI differs from that matrix for fractional pages.
    let (device_x, device_y) = if rasterizer.is_some() && width > 0.0 && height > 0.0 {
        (pix_width as f32 / width, pix_height as f32 / height)
    } else {
        (x_scale, y_scale)
    };
    let initial_transform = Affine::scale_non_uniform(device_x as f64, device_y as f64)
        * page.initial_transform(true).to_kurbo();
    let mut state = Context::new(
        initial_transform,
        Rect::new(0.0, 0.0, pix_width as f64, pix_height as f64),
        &cache.interpreter_cache,
        page.xref(),
        interpreter_settings.clone(),
    );

    let vc_settings = vello_cpu::RenderSettings {
        level: Level::new(),
        num_threads: 0,
        render_mode: RenderMode::OptimizeSpeed,
    };

    let mut device = Renderer::new(pix_width, pix_height, vc_settings, cache);

    device.native_text = rasterizer;
    device.ctx.set_paint(render_settings.bg_color);
    device
        .ctx
        .fill_rect(&Rect::new(0.0, 0.0, pix_width as f64, pix_height as f64));
    let mut clip_path = page.intersected_crop_box().to_kurbo().to_path(0.1);
    clip_path.apply_affine(initial_transform);
    device.push_clip_path(&ClipPath {
        path: clip_path,
        fill: FillRule::NonZero,
    });

    let native_static = device.native_text.is_some();
    if !native_static {
        device.push_transparency_group(1.0, None, BlendMode::Normal);
    }
    interpret_page(page, &mut state, &mut device);

    if !native_static {
        device.pop_transparency_group();
    }

    device.pop_clip_path();

    let mut pixmap = Pixmap::new(pix_width, pix_height);
    let mut resources = vello_cpu::Resources::default();
    device.ctx.render_to_pixmap(&mut resources, &mut pixmap);

    let failure = device.text_failure.borrow().clone();
    (pixmap, failure)
}

// Just a convenience method for testing.
#[doc(hidden)]
pub fn render_pdf(
    pdf: &Pdf,
    scale: f32,
    settings: InterpreterSettings,
    range: Option<RangeInclusive<usize>>,
) -> Option<Vec<Pixmap>> {
    let cache = RenderCache::new();
    let rendered = pdf
        .pages()
        .iter()
        .enumerate()
        .flat_map(|(idx, page)| {
            if range.clone().is_some_and(|range| !range.contains(&idx)) {
                return None;
            }

            let pixmap = render(
                page,
                &cache,
                &settings,
                &RenderSettings {
                    x_scale: scale,
                    y_scale: scale,
                    bg_color: WHITE,
                    ..Default::default()
                },
            );

            Some(pixmap)
        })
        .collect();

    Some(rendered)
}

pub(crate) fn derive_settings(settings: &vello_cpu::RenderSettings) -> vello_cpu::RenderSettings {
    vello_cpu::RenderSettings {
        num_threads: 0,
        ..*settings
    }
}
