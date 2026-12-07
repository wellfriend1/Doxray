//! Page-relative geometry. Every box and point in the canonical model is in
//! 0..=1 page units (x to the right, y down), so results do not depend on the
//! resolution of any image; renderers convert to their own units.

use serde::{Deserialize, Serialize};

/// A point in page-relative units.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PointN {
    pub x: f32,
    pub y: f32,
}

/// An axis-aligned box in page-relative units: `[x0, y0, x1, y1]` with
/// `x0 <= x1` and `y0 <= y1`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "[f32; 4]", into = "[f32; 4]")]
pub struct BoxN {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl From<[f32; 4]> for BoxN {
    fn from(v: [f32; 4]) -> Self {
        BoxN::new(v[0], v[1], v[2], v[3])
    }
}

impl From<BoxN> for [f32; 4] {
    fn from(b: BoxN) -> Self {
        [b.x0, b.y0, b.x1, b.y1]
    }
}

impl BoxN {
    /// Builds a box from any two corners, ordering and clamping to 0..=1.
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        let c = |v: f32| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        let (x0, x1, y0, y1) = (c(x0), c(x1), c(y0), c(y1));
        let (x0, x1) = (x0.min(x1), x0.max(x1));
        let (y0, y1) = (y0.min(y1), y0.max(y1));
        BoxN { x0, y0, x1, y1 }
    }

    /// Converts a pixel box on an image of `width` x `height` pixels.
    pub fn from_pixels(px: PixelBox, width: u32, height: u32) -> Self {
        let (w, h) = (width.max(1) as f32, height.max(1) as f32);
        BoxN::new(
            px.x0 as f32 / w,
            px.y0 as f32 / h,
            px.x1 as f32 / w,
            px.y1 as f32 / h,
        )
    }

    /// Converts to a pixel box on an image of `width` x `height` pixels,
    /// rounding outwards so the pixel box always covers the page box.
    pub fn to_pixels(&self, width: u32, height: u32) -> PixelBox {
        let (w, h) = (width as f32, height as f32);
        PixelBox {
            x0: (self.x0 * w).floor().max(0.0) as u32,
            y0: (self.y0 * h).floor().max(0.0) as u32,
            x1: ((self.x1 * w).ceil() as u32).min(width),
            y1: ((self.y1 * h).ceil() as u32).min(height),
        }
    }

    pub fn width(&self) -> f32 {
        self.x1 - self.x0
    }

    pub fn height(&self) -> f32 {
        self.y1 - self.y0
    }

    pub fn area(&self) -> f32 {
        self.width() * self.height()
    }

    pub fn center(&self) -> PointN {
        PointN {
            x: (self.x0 + self.x1) / 2.0,
            y: (self.y0 + self.y1) / 2.0,
        }
    }

    /// The smallest box covering both.
    pub fn union(&self, other: &BoxN) -> BoxN {
        BoxN::new(
            self.x0.min(other.x0),
            self.y0.min(other.y0),
            self.x1.max(other.x1),
            self.y1.max(other.y1),
        )
    }

    /// The overlap, if any.
    pub fn intersection(&self, other: &BoxN) -> Option<BoxN> {
        let (x0, y0) = (self.x0.max(other.x0), self.y0.max(other.y0));
        let (x1, y1) = (self.x1.min(other.x1), self.y1.min(other.y1));
        (x1 > x0 && y1 > y0).then(|| BoxN::new(x0, y0, x1, y1))
    }

    /// Intersection over union, 0 when either box is empty.
    pub fn iou(&self, other: &BoxN) -> f32 {
        let inter = self.intersection(other).map(|b| b.area()).unwrap_or(0.0);
        let union = self.area() + other.area() - inter;
        if union <= 0.0 { 0.0 } else { inter / union }
    }

    /// Grows the box by `fraction` of its own size on every side.
    pub fn expand(&self, fraction: f32) -> BoxN {
        let (dx, dy) = (self.width() * fraction, self.height() * fraction);
        BoxN::new(self.x0 - dx, self.y0 - dy, self.x1 + dx, self.y1 + dy)
    }

    /// The box's corners clockwise from top-left, as a polygon.
    pub fn polygon(&self) -> Vec<PointN> {
        self.corners().to_vec()
    }

    /// The box's corners clockwise from top-left.
    pub fn corners(&self) -> [PointN; 4] {
        [
            PointN {
                x: self.x0,
                y: self.y0,
            },
            PointN {
                x: self.x1,
                y: self.y0,
            },
            PointN {
                x: self.x1,
                y: self.y1,
            },
            PointN {
                x: self.x0,
                y: self.y1,
            },
        ]
    }
}

/// An axis-aligned box in pixels: `[x0, x1)` by `[y0, y1)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PixelBox {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl PixelBox {
    pub fn width(&self) -> u32 {
        self.x1.saturating_sub(self.x0)
    }

    pub fn height(&self) -> u32 {
        self.y1.saturating_sub(self.y0)
    }

    pub fn union(&self, o: &PixelBox) -> PixelBox {
        PixelBox {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }
}

/// A polygon's points. Every polygon the engine makes is a quadrilateral,
/// held inline (no allocation: a page of a million words holds two million
/// geometries); any other length, as read from outside, is kept as given.
/// It serializes as the list of points, compares by its points, and reads
/// as a slice.
#[derive(Clone)]
pub struct Polygon(PolygonPoints);

#[derive(Clone)]
enum PolygonPoints {
    Quad([PointN; 4]),
    Other(Vec<PointN>),
}

impl Polygon {
    pub fn as_slice(&self) -> &[PointN] {
        match &self.0 {
            PolygonPoints::Quad(q) => q,
            PolygonPoints::Other(v) => v,
        }
    }

    pub fn as_mut_slice(&mut self) -> &mut [PointN] {
        match &mut self.0 {
            PolygonPoints::Quad(q) => q,
            PolygonPoints::Other(v) => v,
        }
    }
}

impl From<[PointN; 4]> for Polygon {
    fn from(q: [PointN; 4]) -> Self {
        Polygon(PolygonPoints::Quad(q))
    }
}

impl From<Vec<PointN>> for Polygon {
    fn from(v: Vec<PointN>) -> Self {
        match <[PointN; 4]>::try_from(v) {
            Ok(q) => q.into(),
            Err(v) => Polygon(PolygonPoints::Other(v)),
        }
    }
}

impl FromIterator<PointN> for Polygon {
    fn from_iter<I: IntoIterator<Item = PointN>>(iter: I) -> Self {
        iter.into_iter().collect::<Vec<_>>().into()
    }
}

impl std::ops::Deref for Polygon {
    type Target = [PointN];
    fn deref(&self) -> &[PointN] {
        self.as_slice()
    }
}

impl std::ops::DerefMut for Polygon {
    fn deref_mut(&mut self) -> &mut [PointN] {
        self.as_mut_slice()
    }
}

impl<'a> IntoIterator for &'a Polygon {
    type Item = &'a PointN;
    type IntoIter = std::slice::Iter<'a, PointN>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a> IntoIterator for &'a mut Polygon {
    type Item = &'a mut PointN;
    type IntoIter = std::slice::IterMut<'a, PointN>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}

impl PartialEq for Polygon {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl std::fmt::Debug for Polygon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl Serialize for Polygon {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.as_slice().serialize(s)
    }
}

impl<'de> Deserialize<'de> for Polygon {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Vec::<PointN>::deserialize(d).map(Polygon::from)
    }
}

/// A box plus its polygon. The polygon equals the box corners unless the
/// region was found rotated or warped on the original image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    pub bbox: BoxN,
    pub polygon: Polygon,
}

impl Geometry {
    pub fn from_box(bbox: BoxN) -> Self {
        Geometry {
            polygon: bbox.corners().into(),
            bbox,
        }
    }
}

/// An affine map from corrected-image coordinates back to the original
/// image, recorded by preprocessing (deskew, rotation, perspective) so every
/// box can be reported on the image the user uploaded.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Affine {
    /// Row-major 2x3: `[a, b, c, d, e, f]` maps `(x, y)` to `(a*x + b*y + c, d*x + e*y + f)`.
    pub m: [f64; 6],
}

impl Affine {
    pub const IDENTITY: Affine = Affine {
        m: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
    };

    pub fn apply(&self, p: PointN) -> PointN {
        let [a, b, c, d, e, f] = self.m;
        let (x, y) = (p.x as f64, p.y as f64);
        PointN {
            x: (a * x + b * y + c) as f32,
            y: (d * x + e * y + f) as f32,
        }
    }

    /// `self` after `first`: applying the result equals applying `first` then `self`.
    pub fn compose(&self, first: &Affine) -> Affine {
        let [a, b, c, d, e, f] = self.m;
        let [p, q, r, s, t, u] = first.m;
        Affine {
            m: [
                a * p + b * s,
                a * q + b * t,
                a * r + b * u + c,
                d * p + e * s,
                d * q + e * t,
                d * r + e * u + f,
            ],
        }
    }

    /// Maps a geometry: the polygon exactly, the box as the polygon's bounds.
    pub fn map_geometry(&self, g: &Geometry) -> Geometry {
        let polygon: Vec<PointN> = g.polygon.iter().map(|p| self.apply(*p)).collect();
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

/// A projective map (3x3 homography) between two pixel frames, recorded by
/// preprocessing when a photo's page quadrilateral was rectified. It maps
/// corrected-image pixels back to the original image's pixels; affine
/// corrections (quarter turns, deskew) are the special case with a
/// `[0, 0, 1]` last row.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Projective {
    /// Row-major 3x3: `(x, y)` maps to `((m0 x + m1 y + m2) / w, (m3 x + m4 y + m5) / w)`
    /// with `w = m6 x + m7 y + m8`.
    pub m: [f64; 9],
}

impl Projective {
    pub const IDENTITY: Projective = Projective {
        m: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
    };

    pub fn from_affine(a: &Affine) -> Projective {
        let [p, q, r, s, t, u] = a.m;
        Projective {
            m: [p, q, r, s, t, u, 0.0, 0.0, 1.0],
        }
    }

    pub fn is_identity(&self) -> bool {
        self.m
            .iter()
            .zip(Projective::IDENTITY.m.iter())
            .all(|(a, b)| (a - b).abs() < 1e-12)
    }

    /// Maps one point (any units the map was built in, normally pixels).
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let m = &self.m;
        let w = m[6] * x + m[7] * y + m[8];
        let w = if w.abs() < 1e-12 { 1e-12 } else { w };
        (
            (m[0] * x + m[1] * y + m[2]) / w,
            (m[3] * x + m[4] * y + m[5]) / w,
        )
    }

    /// `self` after `first`: applying the result equals applying `first` then `self`.
    pub fn compose(&self, first: &Projective) -> Projective {
        let (a, b) = (&self.m, &first.m);
        let mut m = [0.0f64; 9];
        for r in 0..3 {
            for c in 0..3 {
                m[r * 3 + c] = (0..3).map(|k| a[r * 3 + k] * b[k * 3 + c]).sum();
            }
        }
        Projective { m }
    }

    /// The inverse map, `None` when the matrix is singular.
    pub fn inverse(&self) -> Option<Projective> {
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
        if det.abs() < 1e-15 || !det.is_finite() {
            return None;
        }
        Some(Projective {
            m: c.map(|v| v / det),
        })
    }

    /// Maps a pixel rectangle `[x0, y0, x1, y1]` on the source frame to a
    /// page-relative geometry on a target image of `to_size` pixels: the
    /// polygon is the four mapped corners (clockwise from top-left), the box
    /// their bounds.
    pub fn map_rect(&self, rect: [f64; 4], to_size: (u32, u32)) -> Geometry {
        let (tw, th) = (to_size.0.max(1) as f64, to_size.1.max(1) as f64);
        let [x0, y0, x1, y1] = rect;
        let polygon: Vec<PointN> = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
            .iter()
            .map(|&(x, y)| {
                let (u, v) = self.apply(x, y);
                PointN {
                    x: ((u / tw) as f32).clamp(0.0, 1.0),
                    y: ((v / th) as f32).clamp(0.0, 1.0),
                }
            })
            .collect();
        let (mut bx0, mut by0, mut bx1, mut by1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in &polygon {
            bx0 = bx0.min(p.x);
            by0 = by0.min(p.y);
            bx1 = bx1.max(p.x);
            by1 = by1.max(p.y);
        }
        Geometry {
            bbox: BoxN::new(bx0, by0, bx1, by1),
            polygon: polygon.into(),
        }
    }

    /// Maps a page-relative geometry on an image of `from_size` pixels to a
    /// page-relative geometry on an image of `to_size` pixels.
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
    fn boxes_order_and_clamp() {
        let b = BoxN::new(0.9, 1.4, -0.2, 0.3);
        assert_eq!(
            b,
            BoxN {
                x0: 0.0,
                y0: 0.3,
                x1: 0.9,
                y1: 1.0
            }
        );
        assert_eq!(BoxN::new(f32::NAN, 0.0, 1.0, 1.0).x0, 0.0);
    }

    #[test]
    fn iou_is_one_for_identical_and_zero_for_disjoint() {
        let a = BoxN::new(0.1, 0.1, 0.3, 0.3);
        assert!((a.iou(&a) - 1.0).abs() < 1e-6);
        assert_eq!(a.iou(&BoxN::new(0.5, 0.5, 0.6, 0.6)), 0.0);
        let half = BoxN::new(0.2, 0.1, 0.4, 0.3);
        assert!((a.iou(&half) - 1.0 / 3.0).abs() < 1e-5);
    }

    #[test]
    fn pixel_round_trip_covers_the_box() {
        let px = PixelBox {
            x0: 10,
            y0: 20,
            x1: 110,
            y1: 70,
        };
        let b = BoxN::from_pixels(px, 1000, 500);
        assert_eq!(b.to_pixels(1000, 500), px);
    }

    #[test]
    fn affine_compose_matches_sequential_application() {
        let shift = Affine {
            m: [1.0, 0.0, 0.1, 0.0, 1.0, 0.2],
        };
        let scale = Affine {
            m: [2.0, 0.0, 0.0, 0.0, 3.0, 0.0],
        };
        let p = PointN { x: 0.25, y: 0.5 };
        let seq = scale.apply(shift.apply(p));
        let comp = scale.compose(&shift).apply(p);
        assert!((seq.x - comp.x).abs() < 1e-6 && (seq.y - comp.y).abs() < 1e-6);
    }

    #[test]
    fn box_serializes_as_an_array() {
        let b = BoxN::new(0.1, 0.2, 0.3, 0.4);
        let json = serde_json::to_string(&b).unwrap();
        assert_eq!(json, "[0.1,0.2,0.3,0.4]");
        assert_eq!(serde_json::from_str::<BoxN>(&json).unwrap(), b);
    }

    #[test]
    fn projective_inverse_compose_and_rect_mapping() {
        let h = Projective {
            m: [1.1, 0.05, 12.0, -0.02, 0.95, 7.0, 0.0001, 0.00005, 1.0],
        };
        let inv = h.inverse().unwrap();
        let (x, y) = inv.apply(h.apply(40.0, 90.0).0, h.apply(40.0, 90.0).1);
        assert!((x - 40.0).abs() < 1e-9 && (y - 90.0).abs() < 1e-9);
        assert!(inv.compose(&h).inverse().is_some());
        assert!(Projective::IDENTITY.is_identity());
        let a = Affine {
            m: [0.0, 1.0, 0.0, -1.0, 0.0, 200.0],
        };
        let p = Projective::from_affine(&a);
        let q = a.apply(PointN { x: 3.0, y: 4.0 });
        let (u, v) = p.apply(3.0, 4.0);
        assert!((u as f32 - q.x).abs() < 1e-5 && (v as f32 - q.y).abs() < 1e-5);
        let g = Projective::IDENTITY.map_rect([10.0, 20.0, 60.0, 40.0], (100, 200));
        assert_eq!(g.bbox, BoxN::new(0.1, 0.1, 0.6, 0.2));
        assert_eq!(g.polygon.len(), 4);
        assert!(Projective { m: [0.0; 9] }.inverse().is_none());
        let json = serde_json::to_string(&h).unwrap();
        assert_eq!(serde_json::from_str::<Projective>(&json).unwrap(), h);
    }
}
