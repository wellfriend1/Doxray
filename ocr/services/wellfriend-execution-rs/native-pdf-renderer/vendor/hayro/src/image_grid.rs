// Destination rectangle rule adapted from PDFium chromium/7891:
// core/fxge/agg/cfx_agg_imagerenderer.cpp (Copyright 2017 The PDFium Authors;
// original code Copyright 2014 Foxit Software Inc.). See LICENSE-PDFIUM.
// Source sampling uses the integer rectangle's pixel centers, as in
// core/fxge/dib/cstretchengine.cpp. No PDFium runtime is used by this worker.
use kurbo::Affine;

const FIXED_ONE: u32 = 65536;

fn weights(source: usize, destination: usize, bilinear: bool) -> Vec<Vec<(usize, u32)>> {
    let scale = source as f64 / destination as f64;
    (0..destination)
        .map(|pixel| {
            if scale < 1.0 {
                let position = pixel as f64 * scale + scale / 2.0;
                if bilinear {
                    let start = (position - 0.5).floor().max(0.0) as usize;
                    let end = ((position + 0.5).floor() as usize).min(source - 1);
                    if start < end {
                        let second =
                            ((position - start as f64 - 0.5) * f64::from(FIXED_ONE)).round() as u32;
                        return vec![(start, FIXED_ONE - second), (end, second)];
                    }
                    return vec![(start.min(source - 1), FIXED_ONE)];
                }
                return vec![(position.floor() as usize, FIXED_ONE)];
            }
            let start = (pixel as f64 * scale).floor() as usize;
            let end = ((pixel as f64 * scale + scale).floor() as usize).min(source - 1);
            let mut values = Vec::with_capacity(end - start + 1);
            let mut remaining = FIXED_ONE;
            let mut rounding_error = 0.0;
            for index in start..end {
                let area_start = (index as f64 / scale).max(pixel as f64);
                let area_end = ((index + 1) as f64 / scale).min((pixel + 1) as f64);
                let weight = (area_end - area_start).max(0.0);
                let fixed = ((weight + rounding_error) * f64::from(FIXED_ONE)).round() as u32;
                values.push((index, fixed));
                remaining = remaining.wrapping_sub(fixed);
                rounding_error = weight - f64::from(fixed) / f64::from(FIXED_ONE);
            }
            if remaining > 0 && remaining <= FIXED_ONE {
                values.push((end, remaining));
            } else if let Some(last) = values.last_mut() {
                last.1 = last.1.wrapping_add(remaining);
            }
            values
        })
        .collect()
}

/// Original fixed16 horizontal/vertical reduction and small-image interpolation.
/// Alpha, general transforms and image-declared interpolation use separate paths.
pub(crate) fn resample_opaque(
    data: &[u8],
    width: usize,
    height: usize,
    channels: usize,
    new_width: usize,
    new_height: usize,
    bilinear: bool,
) -> Option<Vec<u8>> {
    if width == 0
        || height == 0
        || new_width == 0
        || new_height == 0
        || [width, height, new_width, new_height]
            .iter()
            .any(|n| *n > usize::from(u16::MAX))
        || !matches!(channels, 1 | 3)
        || width.checked_mul(height)?.checked_mul(channels)? != data.len()
    {
        return None;
    }
    let intermediate_size = new_width.checked_mul(height)?.checked_mul(channels)?;
    let output_size = new_width.checked_mul(new_height)?.checked_mul(4)?;
    if intermediate_size.checked_add(output_size)? > 128 << 20 {
        return None;
    }
    let x_weights = weights(width, new_width, bilinear);
    let y_weights = weights(height, new_height, bilinear);
    let mut intermediate = vec![0u8; intermediate_size];
    for y in 0..height {
        for (x, weights) in x_weights.iter().enumerate() {
            for c in 0..channels {
                let sum: u32 = weights
                    .iter()
                    .map(|(source, weight)| {
                        u32::from(data[(y * width + source) * channels + c]) * weight
                    })
                    .sum();
                intermediate[(y * new_width + x) * channels + c] = (sum >> 16) as u8;
            }
        }
    }
    let mut output = vec![0u8; output_size];
    for (y, weights) in y_weights.iter().enumerate() {
        for x in 0..new_width {
            for c in 0..3 {
                let channel = if channels == 1 { 0 } else { c };
                let sum: u32 = weights
                    .iter()
                    .map(|(source, weight)| {
                        u32::from(intermediate[(source * new_width + x) * channels + channel])
                            * weight
                    })
                    .sum();
                output[(y * new_width + x) * 4 + c] = (sum >> 16) as u8;
            }
            output[(y * new_width + x) * 4 + 3] = 255;
        }
    }
    Some(output)
}

/// Align an axis-aligned image's sampling grid with its integer destination.
/// General transforms, interpolation and degenerate images use their old path.
pub(crate) fn destination_grid(transform: Affine, width: u16, height: u16) -> Option<Affine> {
    let [a, b, c, d, e, f] = transform.as_coeffs();
    if width == 0
        || height == 0
        || b != 0.0
        || c != 0.0
        || a == 0.0
        || d == 0.0
        || ![a, b, c, d, e, f].iter().all(|v| v.is_finite())
    {
        return None;
    }
    let x_end = e + a * f64::from(width);
    let y_end = f + d * f64::from(height);
    if !x_end.is_finite() || !y_end.is_finite() {
        return None;
    }
    let left = e.min(x_end).floor();
    let right = e.max(x_end).ceil();
    let top = f.min(y_end).floor();
    let bottom = f.max(y_end).ceil();
    let x_scale = (right - left) / f64::from(width) * a.signum();
    let y_scale = (bottom - top) / f64::from(height) * d.signum();
    Some(Affine::new([
        x_scale,
        0.0,
        0.0,
        y_scale,
        if a > 0.0 { left } else { right },
        if d > 0.0 { top } else { bottom },
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_page_reduction_preserves_original_fixed16_rounding() {
        let rgb: Vec<u8> = (0..19 * 11)
            .flat_map(|i| {
                [
                    (i * 13 % 256) as u8,
                    (i * 31 % 256) as u8,
                    (i * 53 % 256) as u8,
                ]
            })
            .collect();
        let reduced = resample_opaque(&rgb, 19, 11, 3, 14, 8, true).unwrap();
        assert_eq!(&reduced[..4], &[52, 28, 59, 255]);
        let average = resample_opaque(&[0, 255, 255, 0], 2, 2, 1, 1, 1, false).unwrap();
        assert_eq!(average, [127, 127, 127, 255]);
        assert!(resample_opaque(&rgb, 19, 11, 3, usize::MAX, 8, false).is_none());
        assert!(resample_opaque(&rgb[..3], 19, 11, 3, 14, 8, false).is_none());
    }

    #[test]
    fn fractional_image_boundary_uses_destination_pixel_center() {
        let grid = destination_grid(
            Affine::new([
                1643.7796 / 19.0,
                0.0,
                0.0,
                951.661874 / 11.0,
                20.0,
                119.44466,
            ]),
            19,
            11,
        )
        .unwrap();
        let source = grid.inverse() * kurbo::Point::new(100.5, 898.5);
        assert_eq!(source.y.floor(), 8.0);
        assert_eq!(
            grid.as_coeffs(),
            [1644.0 / 19.0, 0.0, 0.0, 953.0 / 11.0, 20.0, 119.0]
        );
    }

    #[test]
    fn reflected_images_keep_their_direction() {
        for a in [-1.25, 1.25] {
            for d in [-2.75, 2.75] {
                let grid =
                    destination_grid(Affine::new([a, 0.0, 0.0, d, 4.2, 8.3]), 7, 11).unwrap();
                let [x, _, _, y, _, _] = grid.as_coeffs();
                assert_eq!(x.signum(), a.signum());
                assert_eq!(y.signum(), d.signum());
                let bounds = grid.transform_rect_bbox(kurbo::Rect::new(0.0, 0.0, 7.0, 11.0));
                assert_eq!(
                    bounds,
                    Affine::new([a, 0.0, 0.0, d, 4.2, 8.3])
                        .transform_rect_bbox(kurbo::Rect::new(0.0, 0.0, 7.0, 11.0))
                        .expand()
                );
            }
        }
    }

    #[test]
    fn general_and_invalid_transforms_are_not_replaced() {
        for matrix in [
            Affine::new([1.0, 0.2, 0.0, 1.0, 0.0, 0.0]),
            Affine::new([0.0, 1.0, -1.0, 0.0, 0.0, 0.0]),
            Affine::new([f64::NAN, 0.0, 0.0, 1.0, 0.0, 0.0]),
            Affine::scale(0.0),
        ] {
            assert!(destination_grid(matrix, 7, 11).is_none());
        }
        assert!(destination_grid(Affine::IDENTITY, 0, 11).is_none());
    }
}
