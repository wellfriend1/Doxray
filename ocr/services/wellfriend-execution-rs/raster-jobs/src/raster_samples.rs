//! Native sample-depth and original profile/flatten/output stages. Wide
//! samples stay wide until the original RGB16-to-sRGB output shift.
use crate::{Failure, Result};
use image::{ImageBuffer, Rgba, RgbaImage};

pub type WidePixels = ImageBuffer<Rgba<u16>, Vec<u16>>;
pub(super) fn narrow(input: &WidePixels) -> RgbaImage {
    ImageBuffer::from_fn(input.width(), input.height(), |x, y| {
        Rgba(input.get_pixel(x, y).0.map(|sample| (sample >> 8) as u8))
    })
}
// Sharp explicitly requests sRGB for composite, even for RGB16/GREY16
// inputs. The original RGB16->sRGB colourspace route is a shift cast of all
// bands, not an additional guessed ICC transform. JPEG flatten occurs first.
pub(super) fn watermark_base(
    decoded: crate::codec::Decoded,
    jpeg: bool,
    background: [u8; 3],
) -> RgbaImage {
    if let Some(mut wide) = decoded.wide_pixels {
        if jpeg && decoded.has_alpha {
            flatten(&mut wide, background);
        }
        narrow(&wide)
    } else {
        let mut pixels = decoded.pixels;
        if jpeg && decoded.has_alpha {
            crate::codec::flatten(&mut pixels, background);
        }
        pixels
    }
}
pub(super) fn flatten(input: &mut WidePixels, background: [u8; 3]) {
    for pixel in input.pixels_mut() {
        let alpha = u64::from(pixel[3]);
        for channel in 0..3 {
            // Original Sharp expands an 8-bit flatten background by256,
            // not257, before the ushort alpha operation.
            pixel[channel] = ((u64::from(pixel[channel]) * alpha
                + (u64::from(background[channel]) << 8) * (65535 - alpha))
                / 65535) as u16;
        }
        pixel[3] = 65535;
    }
}
pub(super) fn profile8(input: &mut RgbaImage, icc: Option<&[u8]>, grey: bool) -> Result<()> {
    let Some(icc) = icc.filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let source_space = if grey {
        crate::raster_profiles::SourceSpace::Grey
    } else {
        crate::raster_profiles::SourceSpace::Rgb
    };
    // Corrupt/incompatible profiles first fall back to the original builtin
    // for the actual source interpretation. Transform construction errors keep
    // samples as in Sharp's catch; Grey ICC is never applied to an RGB frame.
    let Ok((profile, intent)) = crate::raster_profiles::input(Some(icc), source_space) else {
        return Ok(());
    };
    let layout = if grey {
        moxcms::Layout::Gray
    } else {
        moxcms::Layout::Rgb
    };
    let Ok(destination) = crate::raster_profiles::destination(false) else {
        return Ok(());
    };
    let Ok(transform) = profile.create_transform_8bit(
        layout,
        &destination,
        moxcms::Layout::Rgb,
        crate::raster_profiles::options(intent),
    ) else {
        return Ok(());
    };
    let row_samples = input.width() as usize * 4;
    let mut working = input.clone();
    let mut colors = vec![0u8; input.width() as usize * 3];
    for row in working.as_mut().chunks_exact_mut(row_samples) {
        let source = if grey {
            row.chunks_exact(4)
                .map(|pixel| pixel[0])
                .collect::<Vec<_>>()
        } else {
            row.chunks_exact(4)
                .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
                .collect::<Vec<_>>()
        };
        transform
            .transform(&source, &mut colors)
            .map_err(|_| Failure("INVALID_IMAGE"))?;
        for (pixel, color) in row.chunks_exact_mut(4).zip(colors.chunks_exact(3)) {
            pixel[..3].copy_from_slice(color);
        }
    }
    *input = working;
    Ok(())
}
pub(super) fn profile16(input: &mut WidePixels, icc: Option<&[u8]>, grey16: bool) -> Result<()> {
    // Original GREY16 interpretation excludes embedded-profile conversion.
    if grey16 {
        return Ok(());
    }
    let Some(icc) = icc.filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let Ok((profile, intent)) =
        crate::raster_profiles::input(Some(icc), crate::raster_profiles::SourceSpace::Rgb)
    else {
        return Ok(());
    };
    let Ok(destination) = crate::raster_profiles::destination(true) else {
        return Ok(());
    };
    let Ok(transform) = profile.create_transform_16bit(
        moxcms::Layout::Rgb,
        &destination,
        moxcms::Layout::Rgb,
        crate::raster_profiles::options(intent),
    ) else {
        return Ok(());
    };
    let row_samples = input.width() as usize * 4;
    let mut working = input.clone();
    let mut colors = vec![0u16; input.width() as usize * 3];
    for row in working.as_mut().chunks_exact_mut(row_samples) {
        let source = row
            .chunks_exact(4)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect::<Vec<_>>();
        transform
            .transform(&source, &mut colors)
            .map_err(|_| Failure("INVALID_IMAGE"))?;
        for (pixel, color) in row.chunks_exact_mut(4).zip(colors.chunks_exact(3)) {
            pixel[..3].copy_from_slice(color);
        }
    }
    *input = working;
    Ok(())
}
