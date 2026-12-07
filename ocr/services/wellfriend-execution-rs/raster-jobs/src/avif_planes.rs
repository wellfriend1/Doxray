//! Native HEIF planar transforms and the installed loader's integer chroma
//! interpolation. Keep per-plane geometry and conversion order before RGB.
use crate::{
    Failure, Result,
    avif::Frame,
    avif_grid::{canvas, geometry},
    avif_transforms::CleanAperture,
};

fn pair(a: u16, b: u16, first: bool) -> u16 {
    let (wa, wb) = if first { (3, 1) } else { (1, 3) };
    ((u32::from(a) * wa + u32::from(b) * wb + 2) / 4) as u16
}
fn bilinear_422(input: &[u16], width: u32, height: u32, output: &mut [u16]) {
    let stride = width.div_ceil(2) as usize;
    let width = width as usize;
    for y in 0..height as usize {
        output[y * width] = input[y * stride];
        if width % 2 == 0 {
            output[y * width + width - 1] = input[y * stride + width / 2 - 1];
        }
        for x in (1..width - 1).step_by(2) {
            let (a, b) = (input[y * stride + x / 2], input[y * stride + x / 2 + 1]);
            output[y * width + x] = pair(a, b, true);
            output[y * width + x + 1] = pair(a, b, false);
        }
    }
}
fn bilinear_420(input: &[u16], width: u32, height: u32, output: &mut [u16]) {
    let stride = width.div_ceil(2) as usize;
    let (width, height) = (width as usize, height as usize);
    let get = |x: usize, y: usize| input[y * stride + x];
    output[0] = get(0, 0);
    // Preserve the installed original's border sample addressing, including
    // its additional division in these border loops. Interior uses x/2,y/2.
    for cx in 0..(width - 1) / 2 {
        output[2 * cx + 1] = pair(get(cx / 2, 0), get(cx / 2 + 1, 0), true);
        output[2 * cx + 2] = pair(get(cx / 2, 0), get(cx / 2 + 1, 0), false);
    }
    if width % 2 == 0 {
        output[width - 1] = get(width / 2 - 1, 0);
    }
    for cy in 0..(height - 1) / 2 {
        output[(2 * cy + 1) * width] = pair(get(0, cy / 2), get(0, cy / 2 + 1), true);
        output[(2 * cy + 2) * width] = pair(get(0, cy / 2), get(0, cy / 2 + 1), false);
    }
    if height % 2 == 0 {
        output[(height - 1) * width] = get(0, height / 2 - 1);
    }
    if width % 2 == 0 {
        for cy in 0..(height - 1) / 2 {
            let (a, b) = (get(width / 2 - 1, cy / 2), get(width / 2 - 1, cy / 2 + 1));
            output[(2 * cy + 1) * width + width - 1] = pair(a, b, true);
            output[(2 * cy + 2) * width + width - 1] = pair(a, b, false);
        }
    }
    if height % 2 == 0 {
        for cx in 0..(width - 1) / 2 {
            let (a, b) = (get(cx / 2, height / 2 - 1), get(cx / 2 + 1, height / 2 - 1));
            output[(height - 1) * width + 2 * cx + 1] = pair(a, b, true);
            output[(height - 1) * width + 2 * cx + 2] = pair(a, b, false);
        }
    }
    if width % 2 == 0 && height % 2 == 0 {
        output[height * width - 1] = get(width / 2 - 1, height / 2 - 1);
    }
    for y in (1..height - 1).step_by(2) {
        for x in (1..width - 1).step_by(2) {
            let samples = [
                get(x / 2, y / 2),
                get(x / 2 + 1, y / 2),
                get(x / 2, y / 2 + 1),
                get(x / 2 + 1, y / 2 + 1),
            ]
            .map(u32::from);
            for (dx, dy, weights) in [
                (0, 0, [9, 3, 3, 1]),
                (1, 0, [3, 9, 1, 3]),
                (0, 1, [3, 1, 9, 3]),
                (1, 1, [1, 3, 3, 9]),
            ] {
                output[(y + dy) * width + x + dx] = ((samples
                    .iter()
                    .zip(weights)
                    .map(|(value, weight)| *value * weight)
                    .sum::<u32>()
                    + 8)
                    / 16) as u16;
            }
        }
    }
}
pub(super) fn to_444(mut frame: Frame, max_pixels: u64, max_decoded: u64) -> Result<Frame> {
    if !matches!(frame.layout, 1 | 2) {
        return Ok(frame);
    }
    let source_layout = frame.layout;
    frame.layout = 3;
    let mut output = canvas(&frame, frame.width, frame.height, max_pixels, max_decoded)?;
    frame.layout = source_layout;
    output.planes[0] = std::mem::take(&mut frame.planes[0]);
    if frame.alpha_depth.is_some() {
        output.planes[3] = std::mem::take(&mut frame.planes[3]);
    }
    for plane in 1..3 {
        if source_layout == 1 {
            bilinear_420(
                &frame.planes[plane],
                frame.width,
                frame.height,
                &mut output.planes[plane],
            );
        } else {
            bilinear_422(
                &frame.planes[plane],
                frame.width,
                frame.height,
                &mut output.planes[plane],
            );
        }
    }
    // Original conversion resolves unspecified input signalling and installs
    // the selected operation's output profile after copying image metadata.
    crate::avif_color_route::resolve_frame_signal(&mut output);
    Ok(output)
}
fn remap(
    frame: &Frame,
    output: &mut Frame,
    map: impl Fn(u32, u32, u32, u32) -> (u32, u32),
) -> Result<()> {
    for plane in 0..4 {
        if !frame.has_plane(plane) {
            continue;
        }
        let (sx, sy) = geometry(frame, plane);
        let (sw, sh) = (frame.width.div_ceil(sx), frame.height.div_ceil(sy));
        let (dw, dh) = (output.width.div_ceil(sx), output.height.div_ceil(sy));
        for y in 0..dh {
            for x in 0..dw {
                let (ix, iy) = map(x, y, sw, sh);
                if ix >= sw || iy >= sh {
                    return Err(Failure("INVALID_IMAGE"));
                }
                output.planes[plane][y as usize * dw as usize + x as usize] =
                    frame.planes[plane][iy as usize * sw as usize + ix as usize];
            }
        }
    }
    Ok(())
}
pub(super) fn apply(
    mut frame: Frame,
    operations: &[([u8; 4], &[u8])],
    max_pixels: u64,
    max_decoded: u64,
) -> Result<Frame> {
    if operations.len() > 4096 {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    for &(kind, value) in operations {
        match &kind {
            b"irot" => {
                if value.len() != 1 {
                    return Err(Failure("INVALID_IMAGE"));
                }
                let quarter = value[0] & 3;
                if quarter == 0 {
                    continue;
                }
                let odd_width = frame.width & 1 != 0;
                let odd_height = frame.height & 1 != 0;
                let convert = frame.layout == 2 && (quarter & 1 != 0 || quarter == 2 && odd_height)
                    || frame.layout == 1
                        && match quarter {
                            1 => odd_width,
                            2 => odd_width || odd_height,
                            _ => odd_height,
                        };
                if convert {
                    frame = to_444(frame, max_pixels, max_decoded)?;
                }
                let (width, height) = if quarter & 1 != 0 {
                    (frame.height, frame.width)
                } else {
                    (frame.width, frame.height)
                };
                let mut output = canvas(&frame, width, height, max_pixels, max_decoded)?;
                remap(&frame, &mut output, |x, y, w, h| match quarter {
                    1 => (w - 1 - y, x),
                    2 => (w - 1 - x, h - 1 - y),
                    _ => (y, h - 1 - x),
                })?;
                frame = output;
            }
            b"imir" => {
                if value.len() != 1 {
                    return Err(Failure("INVALID_IMAGE"));
                }
                let horizontal = value[0] & 1 != 0;
                if frame.layout == 2 && horizontal && frame.width & 1 != 0
                    || frame.layout == 1 && (frame.width & 1 != 0 || frame.height & 1 != 0)
                {
                    frame = to_444(frame, max_pixels, max_decoded)?;
                }
                let mut output =
                    canvas(&frame, frame.width, frame.height, max_pixels, max_decoded)?;
                remap(&frame, &mut output, |x, y, w, h| {
                    if horizontal {
                        (w - 1 - x, y)
                    } else {
                        (x, h - 1 - y)
                    }
                })?;
                frame = output;
            }
            b"clap" => {
                let (left, top, width, height) =
                    CleanAperture::parse(value)?.bounds(frame.width, frame.height)?;
                if frame.layout == 2 && left & 1 != 0
                    || frame.layout == 1 && (left & 1 != 0 || top & 1 != 0)
                {
                    frame = to_444(frame, max_pixels, max_decoded)?;
                }
                let mut output = canvas(&frame, width, height, max_pixels, max_decoded)?;
                for plane in 0..4 {
                    if !frame.has_plane(plane) {
                        continue;
                    }
                    let (sx, sy) = geometry(&frame, plane);
                    let (sw, dw, dh) = (
                        frame.width.div_ceil(sx),
                        width.div_ceil(sx),
                        height.div_ceil(sy),
                    );
                    let (px, py) = (left / sx, top / sy);
                    for y in 0..dh {
                        let source = (py + y) as usize * sw as usize + px as usize;
                        let destination = y as usize * dw as usize;
                        output.planes[plane][destination..destination + dw as usize]
                            .copy_from_slice(&frame.planes[plane][source..source + dw as usize]);
                    }
                }
                frame = output;
            }
            _ => return Err(Failure("NATIVE_AVIF_TRANSFORM_PENDING")),
        }
    }
    Ok(frame)
}
