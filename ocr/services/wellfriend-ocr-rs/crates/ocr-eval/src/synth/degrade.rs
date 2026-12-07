//! Degradations of a clean page. Each geometric step returns its map from
//! the previous image to the new one, so the ground truth follows exactly.
//!
//! Whatever order a spec lists them in, they run in the order a real page
//! meets them: paper (low contrast, uneven light), then the camera or
//! scanner geometry (skew, quarter turn, perspective), then optics (blur),
//! sensor noise, and finally JPEG compression.

use ocr_vision::{Gray, Homography, rotate, rotate_quarter};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::rng::Rng;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Degradation {
    /// Additive Gaussian noise with this standard deviation (grey levels).
    Noise { sigma: f64 },
    /// Gaussian blur with this standard deviation (pixels).
    Blur { sigma: f64 },
    /// JPEG round trip at this quality.
    Jpeg { quality: u8 },
    /// Content turned clockwise by this many degrees on a white canvas.
    Skew { degrees: f64 },
    /// Content turned clockwise by 90, 180 or 270 degrees.
    Rotate { degrees: u16 },
    /// A photo of the page on a darker surface; corner displacement up to
    /// `strength` x 8 % of the page size.
    Perspective { strength: f64 },
    /// Uneven light: the paper darkens by up to `strength` (0..1).
    Illumination { strength: f64 },
    /// Ink and paper grey levels.
    LowContrast { ink: u8, paper: u8 },
}

impl Degradation {
    fn stage(&self) -> u8 {
        match self {
            Degradation::LowContrast { .. } | Degradation::Illumination { .. } => 0,
            Degradation::Skew { .. }
            | Degradation::Rotate { .. }
            | Degradation::Perspective { .. } => 1,
            Degradation::Blur { .. } => 2,
            Degradation::Noise { .. } => 3,
            Degradation::Jpeg { .. } => 4,
        }
    }
}

fn inverse_of(c: &ocr_vision::Correction) -> Homography {
    Homography::from_affine(&c.to_original)
        .inverse()
        .unwrap_or(Homography::IDENTITY)
}

fn gaussian_blur(img: &Gray, sigma: f64) -> Gray {
    let r = (sigma * 3.0).ceil().max(1.0) as i64;
    let kernel: Vec<f64> = (-r..=r)
        .map(|i| (-(i * i) as f64 / (2.0 * sigma * sigma)).exp())
        .collect();
    let sum: f64 = kernel.iter().sum();
    let kernel: Vec<f64> = kernel.iter().map(|k| k / sum).collect();
    let (w, h) = (img.width as i64, img.height as i64);
    let mut tmp = vec![0.0f64; (w * h) as usize];
    tmp.par_chunks_mut(w as usize)
        .enumerate()
        .for_each(|(y, row)| {
            for x in 0..w {
                let mut acc = 0.0;
                for (k, kv) in kernel.iter().enumerate() {
                    let xx = (x + k as i64 - r).clamp(0, w - 1);
                    acc += kv * img.data[(y as i64 * w + xx) as usize] as f64;
                }
                row[x as usize] = acc;
            }
        });
    let mut out = vec![0u8; (w * h) as usize];
    out.par_chunks_mut(w as usize)
        .enumerate()
        .for_each(|(y, row)| {
            for x in 0..w {
                let mut acc = 0.0;
                for (k, kv) in kernel.iter().enumerate() {
                    let yy = (y as i64 + k as i64 - r).clamp(0, h - 1);
                    acc += kv * tmp[(yy * w + x) as usize];
                }
                row[x as usize] = acc.round().clamp(0.0, 255.0) as u8;
            }
        });
    Gray {
        width: img.width,
        height: img.height,
        data: out,
    }
}

fn perspective(img: &Gray, strength: f64, rng: &mut Rng) -> (Gray, Homography) {
    let (w, h) = (img.width as f64, img.height as f64);
    let (ow, oh) = ((w * 1.24).round(), (h * 1.24).round());
    let (mx, my) = (w * 0.12, h * 0.12);
    let j = |rng: &mut Rng, s: f64| rng.range(-s, s);
    let (sx, sy) = (w * 0.08 * strength, h * 0.08 * strength);
    let quad = [
        (mx + j(rng, sx), my + j(rng, sy)),
        (mx + w + j(rng, sx), my + j(rng, sy)),
        (mx + w + j(rng, sx), my + h + j(rng, sy)),
        (mx + j(rng, sx), my + h + j(rng, sy)),
    ];
    let to_output = Homography::from_points([(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)], quad)
        .unwrap_or(Homography::IDENTITY);
    let back = to_output.inverse().unwrap_or(Homography::IDENTITY);
    let surface = rng.range(50.0, 110.0) as u8;
    let (ow, oh) = (ow as u32, oh as u32);
    let mut data = vec![surface; ow as usize * oh as usize];
    data.par_chunks_mut(ow as usize)
        .enumerate()
        .for_each(|(v, row)| {
            for (u, out) in row.iter_mut().enumerate() {
                let (x, y) = back.apply(u as f64 + 0.5, v as f64 + 0.5);
                *out = img.sample_bilinear(x - 0.5, y - 0.5, surface);
            }
        });
    (
        Gray {
            width: ow,
            height: oh,
            data,
        },
        to_output,
    )
}

fn jpeg_round_trip(img: &Gray, quality: u8) -> Gray {
    let gray = ocr_raster::GrayImage::from_raw(img.width, img.height, img.data.clone())
        .unwrap_or_default();
    let Ok(bytes) = ocr_raster::encode_jpeg_gray(&gray, quality) else {
        return img.clone();
    };
    match ocr_raster::decode_first_frame(&bytes) {
        Ok(rgb) => Gray {
            width: rgb.width(),
            height: rgb.height(),
            data: ocr_raster::to_gray(&rgb).into_raw(),
        },
        Err(_) => img.clone(),
    }
}

/// Applies degradations; returns the image and the map from clean-page
/// pixels to output pixels.
pub fn apply(clean: Gray, degradations: &[Degradation], rng: &mut Rng) -> (Gray, Homography) {
    let mut steps: Vec<&Degradation> = degradations.iter().collect();
    steps.sort_by_key(|d| d.stage());
    let mut img = clean;
    let mut to_output = Homography::IDENTITY;
    for d in steps {
        match *d {
            Degradation::LowContrast { ink, paper } => {
                let (i, p) = (ink as f64, paper as f64);
                img.data
                    .par_iter_mut()
                    .for_each(|v| *v = (p - (p - i) * (255.0 - *v as f64) / 255.0).round() as u8);
            }
            Degradation::Illumination { strength } => {
                let (w, h) = (img.width as f64, img.height as f64);
                let (cx, cy) = (rng.range(0.0, w), rng.range(0.0, h));
                let diag = w.hypot(h);
                let tilt = rng.range(0.0, std::f64::consts::TAU);
                let width = img.width as usize;
                img.data
                    .par_chunks_mut(width)
                    .enumerate()
                    .for_each(|(y, row)| {
                        for (x, v) in row.iter_mut().enumerate() {
                            let (fx, fy) = (x as f64, y as f64);
                            let ramp = 0.5
                                + 0.5
                                    * (((fx - w / 2.0) * tilt.cos() + (fy - h / 2.0) * tilt.sin())
                                        / (diag / 2.0));
                            let r2 = ((fx - cx).powi(2) + (fy - cy).powi(2)) / (diag * diag);
                            let f = 1.0
                                - strength
                                    * (0.65 * ramp.clamp(0.0, 1.0) + 0.35 * (r2 * 4.0).min(1.0));
                            *v = (*v as f64 * f).round().clamp(0.0, 255.0) as u8;
                        }
                    });
            }
            Degradation::Skew { degrees } => {
                let (r, c) = rotate(&img, degrees, 255);
                img = r;
                to_output = inverse_of(&c).compose(&to_output);
            }
            Degradation::Rotate { degrees } => {
                let (r, c) = rotate_quarter(&img, degrees);
                img = r;
                to_output = inverse_of(&c).compose(&to_output);
            }
            Degradation::Perspective { strength } => {
                let (r, h) = perspective(&img, strength, rng);
                img = r;
                to_output = h.compose(&to_output);
            }
            Degradation::Blur { sigma } => img = gaussian_blur(&img, sigma),
            Degradation::Noise { sigma } => {
                let mut local = rng.fork();
                for v in img.data.iter_mut() {
                    *v = (*v as f64 + sigma * local.normal())
                        .round()
                        .clamp(0.0, 255.0) as u8;
                }
            }
            Degradation::Jpeg { quality } => img = jpeg_round_trip(&img, quality),
        }
    }
    (img, to_output)
}
