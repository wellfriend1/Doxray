//! Native indexed PNG with exact colors and premultiplied RGBA quantization.
//! Original Sharp/libimagequant quantizer, effort and diffusion fidelity remain
//! unqualified. This source never invokes an external transformation engine.
use crate::{Failure, Result};
use image::RgbaImage;
use std::{collections::BTreeMap, io::Write};

fn reserve<T>(items: usize) -> Result<Vec<T>> {
    let mut data = Vec::new();
    data.try_reserve_exact(items)
        .map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
    Ok(data)
}
fn premultiply(pixel: &[u8]) -> [u8; 4] {
    let alpha = u32::from(pixel[3]);
    [
        ((u32::from(pixel[0]) * alpha + 127) / 255) as u8,
        ((u32::from(pixel[1]) * alpha + 127) / 255) as u8,
        ((u32::from(pixel[2]) * alpha + 127) / 255) as u8,
        pixel[3],
    ]
}
fn straight(pixel: [u8; 4]) -> [u8; 4] {
    if pixel[3] == 0 {
        return [0; 4];
    }
    let alpha = u32::from(pixel[3]);
    [
        ((u32::from(pixel[0]) * 255 + alpha / 2) / alpha).min(255) as u8,
        ((u32::from(pixel[1]) * 255 + alpha / 2) / alpha).min(255) as u8,
        ((u32::from(pixel[2]) * 255 + alpha / 2) / alpha).min(255) as u8,
        pixel[3],
    ]
}

pub fn encode(pixels: &RgbaImage, has_alpha: bool, destination: &mut impl Write) -> Result<()> {
    let count = (pixels.width() as usize)
        .checked_mul(pixels.height() as usize)
        .ok_or(Failure("IMAGE_TOO_LARGE"))?;
    let mut colors = Vec::<[u8; 4]>::new();
    let mut catalogue = BTreeMap::<[u8; 4], u8>::new();
    let mut exact = true;
    for pixel in pixels.pixels() {
        if !catalogue.contains_key(&pixel.0) {
            if colors.len() == 256 {
                exact = false;
                break;
            }
            catalogue.insert(pixel.0, colors.len() as u8);
            colors.push(pixel.0);
        }
    }
    let mut indices = reserve::<u8>(count)?;
    if exact {
        indices.extend(pixels.pixels().map(|pixel| catalogue[&pixel.0]));
    } else {
        let mut training = reserve::<u8>(count.checked_mul(4).ok_or(Failure("IMAGE_TOO_LARGE"))?)?;
        for pixel in pixels.pixels() {
            training.extend_from_slice(&premultiply(&pixel.0));
        }
        // The all-sample native network produces an actual256-entry RGBA
        // palette; exact-color images bypass quantization completely.
        let quantizer = color_quant::NeuQuant::new(1, 256, &training);
        let premultiplied = quantizer.color_map_rgba();
        colors = premultiplied
            .chunks_exact(4)
            .map(|pixel| straight(pixel.try_into().unwrap()))
            .collect();
        if !has_alpha {
            for color in &mut colors {
                color[3] = 255;
            }
        }
        let width = pixels.width() as usize;
        let mut current = reserve::<[f64; 4]>(width + 2)?;
        current.resize(width + 2, [0.0; 4]);
        let mut next = current.clone();
        indices.resize(count, 0);
        for y in 0..pixels.height() as usize {
            let reverse = y & 1 != 0;
            for step in 0..width {
                let x = if reverse { width - 1 - step } else { step };
                let source = &training[(y * width + x) * 4..(y * width + x + 1) * 4];
                let mut sample = [0u8; 4];
                for c in 0..4 {
                    sample[c] = (f64::from(source[c]) + current[x + 1][c])
                        .round()
                        .clamp(0.0, 255.0) as u8;
                }
                if !has_alpha {
                    sample[3] = 255;
                }
                for c in 0..3 {
                    sample[c] = sample[c].min(sample[3]);
                }
                let index = quantizer.index_of(&sample);
                indices[y * width + x] =
                    u8::try_from(index).map_err(|_| Failure("PROCESSING_FAILED"))?;
                let color = premultiply(&colors[index]);
                for c in 0..4 {
                    if !has_alpha && c == 3 {
                        continue;
                    }
                    let difference = f64::from(sample[c]) - f64::from(color[c]);
                    if reverse {
                        current[x][c] += difference * 7.0 / 16.0;
                        next[x + 2][c] += difference * 3.0 / 16.0;
                        next[x + 1][c] += difference * 5.0 / 16.0;
                        next[x][c] += difference / 16.0;
                    } else {
                        current[x + 2][c] += difference * 7.0 / 16.0;
                        next[x][c] += difference * 3.0 / 16.0;
                        next[x + 1][c] += difference * 5.0 / 16.0;
                        next[x + 2][c] += difference / 16.0;
                    }
                }
            }
            std::mem::swap(&mut current, &mut next);
            next.fill([0.0; 4]);
        }
    }
    if colors.is_empty() || indices.len() != count {
        return Err(Failure("INVALID_NATIVE_OUTPUT"));
    }
    let mut palette = Vec::with_capacity(colors.len() * 3);
    let mut alpha = Vec::with_capacity(colors.len());
    for color in &colors {
        palette.extend_from_slice(&color[..3]);
        alpha.push(color[3]);
    }
    while alpha.last() == Some(&255) {
        alpha.pop();
    }
    let mut encoder = png::Encoder::new(destination, pixels.width(), pixels.height());
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_palette(palette);
    if !alpha.is_empty() {
        encoder.set_trns(alpha);
    }
    encoder.set_deflate_compression(png::DeflateCompression::Level(9));
    // Compression leaves adaptiveFiltering at its original false default;
    // the separate conversion branch explicitly requests adaptive filtering.
    encoder.set_filter(png::Filter::NoFilter);
    let mut writer = encoder
        .write_header()
        .map_err(|_| Failure("PROCESSING_FAILED"))?;
    writer
        .write_image_data(&indices)
        .map_err(|_| Failure("PROCESSING_FAILED"))?;
    writer.finish().map_err(|_| Failure("PROCESSING_FAILED"))
}
