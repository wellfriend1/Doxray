//! Recorded corrections. Every geometric correction returns how to map a
//! point on the corrected image back to the image it was made from, so
//! boxes found after preprocessing are reported on the upload (plan §6.2).

use ocr_core::{Affine, BoxN, Geometry, PointN};

/// An affine correction (deskew or a quarter turn), in pixel units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Correction {
    /// Corrected-image pixel coordinates (continuous, pixel edges at
    /// integers) to original-image pixel coordinates.
    pub to_original: Affine,
    pub corrected_size: (u32, u32),
    pub original_size: (u32, u32),
}

impl Correction {
    pub fn identity(width: u32, height: u32) -> Correction {
        Correction {
            to_original: Affine::IDENTITY,
            corrected_size: (width, height),
            original_size: (width, height),
        }
    }

    /// The same mapping in page-relative units (0..=1 on both images), as
    /// [`Affine::map_geometry`] expects.
    pub fn to_page_units(&self) -> Affine {
        let [a, b, c, d, e, f] = self.to_original.m;
        let (wc, hc) = (
            self.corrected_size.0.max(1) as f64,
            self.corrected_size.1.max(1) as f64,
        );
        let (wo, ho) = (
            self.original_size.0.max(1) as f64,
            self.original_size.1.max(1) as f64,
        );
        Affine {
            m: [
                a * wc / wo,
                b * hc / wo,
                c / wo,
                d * wc / ho,
                e * hc / ho,
                f / ho,
            ],
        }
    }

    /// `self` applied after `first` (`first` corrected the original, `self`
    /// corrected `first`'s output): the result maps `self`'s output to
    /// `first`'s input.
    pub fn then(&self, first: &Correction) -> Correction {
        Correction {
            to_original: first.to_original.compose(&self.to_original),
            corrected_size: self.corrected_size,
            original_size: first.original_size,
        }
    }

    /// Maps a pixel point on the corrected image to the original image.
    pub fn map_point(&self, x: f64, y: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.to_original.m;
        (a * x + b * y + c, d * x + e * y + f)
    }
}

/// A projective map (3x3, row-major, `m[8]` normally 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Homography {
    pub m: [f64; 9],
}

impl Homography {
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let m = &self.m;
        let w = m[6] * x + m[7] * y + m[8];
        (
            (m[0] * x + m[1] * y + m[2]) / w,
            (m[3] * x + m[4] * y + m[5]) / w,
        )
    }

    pub const IDENTITY: Homography = Homography {
        m: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
    };

    /// An affine map as a homography.
    pub fn from_affine(a: &Affine) -> Homography {
        let [p, q, r, s, t, u] = a.m;
        Homography {
            m: [p, q, r, s, t, u, 0.0, 0.0, 1.0],
        }
    }

    /// `self` after `first`.
    pub fn compose(&self, first: &Homography) -> Homography {
        let (a, b) = (&self.m, &first.m);
        let mut m = [0.0f64; 9];
        for r in 0..3 {
            for c in 0..3 {
                m[r * 3 + c] = (0..3).map(|k| a[r * 3 + k] * b[k * 3 + c]).sum();
            }
        }
        Homography { m }
    }

    /// The inverse map, `None` when singular.
    pub fn inverse(&self) -> Option<Homography> {
        let m = &self.m;
        let c = [
            m[4] * m[8] - m[5] * m[7],
            m[2] * m[7] - m[1] * m[8],
            m[1] * m[5] - m[2] * m[4],
            m[5] * m[6] - m[3] * m[8],
            m[0] * m[8] - m[2] * m[6],
            m[2] * m[3] - m[0] * m[5],
            m[3] * m[7] - m[4] * m[6],
            m[1] * m[6] - m[0] * m[7],
            m[0] * m[4] - m[1] * m[3],
        ];
        let det = m[0] * c[0] + m[1] * c[3] + m[2] * c[6];
        if det.abs() < 1e-15 {
            return None;
        }
        Some(Homography {
            m: c.map(|v| v / det),
        })
    }

    /// The homography taking each `from[i]` to `to[i]` (direct linear
    /// transform on four correspondences, `h33 = 1`). `None` when the points
    /// are degenerate.
    pub fn from_points(from: [(f64, f64); 4], to: [(f64, f64); 4]) -> Option<Homography> {
        let mut a = [[0.0f64; 9]; 8];
        for i in 0..4 {
            let ((x, y), (u, v)) = (from[i], to[i]);
            a[2 * i] = [x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y, u];
            a[2 * i + 1] = [0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y, v];
        }
        // Gaussian elimination with partial pivoting on the 8x8 system.
        for col in 0..8 {
            let pivot = (col..8).max_by(|&p, &q| a[p][col].abs().total_cmp(&a[q][col].abs()))?;
            if a[pivot][col].abs() < 1e-12 {
                return None;
            }
            a.swap(col, pivot);
            for row in 0..8 {
                if row != col {
                    let f = a[row][col] / a[col][col];
                    if f != 0.0 {
                        let pivot_row = a[col];
                        for (v, p) in a[row].iter_mut().zip(pivot_row).skip(col) {
                            *v -= f * p;
                        }
                    }
                }
            }
        }
        let mut m = [0.0f64; 9];
        for i in 0..8 {
            m[i] = a[i][8] / a[i][i];
        }
        m[8] = 1.0;
        m.iter().all(|v| v.is_finite()).then_some(Homography { m })
    }

    /// Maps a page-relative geometry: points scale from the corrected image
    /// (`from_size`) through the homography to the original (`to_size`).
    pub fn map_geometry(
        &self,
        g: &Geometry,
        from_size: (u32, u32),
        to_size: (u32, u32),
    ) -> Geometry {
        let (fw, fh) = (from_size.0 as f64, from_size.1 as f64);
        let (tw, th) = (to_size.0.max(1) as f64, to_size.1.max(1) as f64);
        let polygon: Vec<PointN> = g
            .polygon
            .iter()
            .map(|p| {
                let (x, y) = self.apply(p.x as f64 * fw, p.y as f64 * fh);
                PointN {
                    x: (x / tw) as f32,
                    y: (y / th) as f32,
                }
            })
            .collect();
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in &polygon {
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
        Geometry {
            bbox: BoxN::new(x0, y0, x1, y1),
            polygon: polygon.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn homography_maps_the_four_points() {
        let from = [(0.0, 0.0), (100.0, 0.0), (100.0, 50.0), (0.0, 50.0)];
        let to = [(10.0, 5.0), (120.0, 12.0), (110.0, 70.0), (4.0, 60.0)];
        let h = Homography::from_points(from, to).unwrap();
        for i in 0..4 {
            let (x, y) = h.apply(from[i].0, from[i].1);
            assert!((x - to[i].0).abs() < 1e-6 && (y - to[i].1).abs() < 1e-6);
        }
        assert!(Homography::from_points([(0.0, 0.0); 4], to).is_none());
        let inv = h.inverse().unwrap();
        let (x, y) = inv.apply(to[2].0, to[2].1);
        assert!((x - 100.0).abs() < 1e-6 && (y - 50.0).abs() < 1e-6);
        let id = inv.compose(&h);
        let (x, y) = id.apply(33.0, 17.0);
        assert!((x - 33.0).abs() < 1e-6 && (y - 17.0).abs() < 1e-6);
    }

    #[test]
    fn page_unit_mapping_matches_pixel_mapping() {
        let c = Correction {
            to_original: Affine {
                m: [0.0, 1.0, 0.0, -1.0, 0.0, 200.0],
            },
            corrected_size: (200, 100),
            original_size: (100, 200),
        };
        let p = c.to_page_units().apply(PointN { x: 0.25, y: 0.5 });
        let (x, y) = c.map_point(50.0, 50.0);
        assert!((p.x as f64 - x / 100.0).abs() < 1e-6 && (p.y as f64 - y / 200.0).abs() < 1e-6);
    }
}
