//! Perspective correction for photos of a page (plan §6.2).
//!
//! 1. Downscale so the long edge is at most 600 px; Sobel gradient
//!    magnitude; threshold it with Otsu's method into an edge map.
//! 2. The largest edge component spanning at least 40 % of the image in
//!    both directions is the page outline candidate; its convex hull is
//!    reduced (Douglas-Peucker) and the four hull vertices enclosing the
//!    largest area form the quadrilateral.
//! 3. The quad is trusted only when it fills at least 92 % of the hull,
//!    covers at least 25 % of the image, is brighter inside than outside
//!    (a page on a darker surface), and is not already an upright rectangle
//!    (corner angles within 1°): otherwise nothing is changed. Corners are
//!    pulled 1.5 work pixels inwards, because the gradient band straddles
//!    the page edge.
//! 4. A homography from the output rectangle to the quad (DLT on the four
//!    corners) drives a bilinear warp. The homography is returned as the
//!    mapping from corrected to original pixels. Curved pages are out of scope.

use rayon::prelude::*;

use crate::binarize::otsu_threshold_histogram;
use crate::components::connected_components;
use crate::image::{Binary, Gray};
use crate::transform::Homography;

#[derive(Clone, Debug)]
pub struct PerspectiveCorrection {
    pub image: Gray,
    /// Corrected pixel coordinates to original pixel coordinates.
    pub to_original: Homography,
    /// The page corners on the original: top-left, top-right, bottom-right, bottom-left.
    pub quad: [(f64, f64); 4],
    pub original_size: (u32, u32),
}

const WORK_LONG_EDGE: u32 = 600;

fn sobel(img: &Gray) -> Gray {
    let (w, h) = (img.width as i64, img.height as i64);
    let mut out = vec![0u8; (w * h) as usize];
    out.par_chunks_mut(w as usize)
        .enumerate()
        .for_each(|(y, row)| {
            let y = y as i64;
            let p = |x: i64, yy: i64| {
                img.data[(yy.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize] as i32
            };
            for x in 0..w {
                let gx = p(x + 1, y - 1) + 2 * p(x + 1, y) + p(x + 1, y + 1)
                    - p(x - 1, y - 1)
                    - 2 * p(x - 1, y)
                    - p(x - 1, y + 1);
                let gy = p(x - 1, y + 1) + 2 * p(x, y + 1) + p(x + 1, y + 1)
                    - p(x - 1, y - 1)
                    - 2 * p(x, y - 1)
                    - p(x + 1, y - 1);
                row[x as usize] = ((gx.abs() + gy.abs()) / 8).min(255) as u8;
            }
        });
    Gray {
        width: img.width,
        height: img.height,
        data: out,
    }
}

fn cross(o: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
}

/// Convex hull (Andrew's monotone chain), counter-clockwise in a y-up frame.
pub fn convex_hull(mut pts: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    pts.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    pts.dedup();
    if pts.len() < 3 {
        return pts;
    }
    let mut lower: Vec<(f64, f64)> = Vec::new();
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper: Vec<(f64, f64)> = Vec::new();
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// Shoelace area of a polygon.
pub fn polygon_area(p: &[(f64, f64)]) -> f64 {
    let n = p.len();
    (0..n)
        .map(|i| p[i].0 * p[(i + 1) % n].1 - p[(i + 1) % n].0 * p[i].1)
        .sum::<f64>()
        .abs()
        / 2.0
}

fn simplify_closed(hull: &[(f64, f64)], max_points: usize) -> Vec<(f64, f64)> {
    if hull.len() <= max_points {
        return hull.to_vec();
    }
    // Drop the vertex whose removal loses the least area until few remain.
    let mut v = hull.to_vec();
    while v.len() > max_points {
        let n = v.len();
        let (idx, _) = (0..n)
            .map(|i| (i, cross(v[(i + n - 1) % n], v[i], v[(i + 1) % n]).abs()))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap_or((0, 0.0));
        v.remove(idx);
    }
    v
}

fn best_quad(hull: &[(f64, f64)]) -> Option<[(f64, f64); 4]> {
    let v = simplify_closed(hull, 24);
    let n = v.len();
    if n < 4 {
        return None;
    }
    let mut best = (0.0, [0usize; 4]);
    for a in 0..n {
        for b in a + 1..n {
            for c in b + 1..n {
                for d in c + 1..n {
                    let area = polygon_area(&[v[a], v[b], v[c], v[d]]);
                    if area > best.0 {
                        best = (area, [a, b, c, d]);
                    }
                }
            }
        }
    }
    let q = best.1.map(|i| v[i]);
    Some(order_corners(q))
}

/// Orders four points as top-left, top-right, bottom-right, bottom-left.
pub fn order_corners(q: [(f64, f64); 4]) -> [(f64, f64); 4] {
    let by = |f: &dyn Fn(&(f64, f64)) -> f64, max: bool| -> (f64, f64) {
        *q.iter()
            .max_by(|a, b| {
                if max {
                    f(a).total_cmp(&f(b))
                } else {
                    f(b).total_cmp(&f(a))
                }
            })
            .unwrap_or(&q[0])
    };
    let tl = by(&|p| p.0 + p.1, false);
    let br = by(&|p| p.0 + p.1, true);
    let tr = by(&|p| p.1 - p.0, false);
    let bl = by(&|p| p.1 - p.0, true);
    [tl, tr, br, bl]
}

fn corner_angles_deviation(q: &[(f64, f64); 4]) -> f64 {
    let mut worst: f64 = 0.0;
    for i in 0..4 {
        let (p, a, b) = (q[i], q[(i + 3) % 4], q[(i + 1) % 4]);
        let (u, v) = ((a.0 - p.0, a.1 - p.1), (b.0 - p.0, b.1 - p.1));
        let cos = (u.0 * v.0 + u.1 * v.1) / ((u.0.hypot(u.1) * v.0.hypot(v.1)).max(1e-9));
        worst = worst.max((cos.clamp(-1.0, 1.0).acos().to_degrees() - 90.0).abs());
    }
    // An upright rectangle also has horizontal and vertical edges.
    let tilt = ((q[1].1 - q[0].1).atan2(q[1].0 - q[0].0))
        .to_degrees()
        .abs();
    worst.max(tilt)
}

fn point_in_quad(q: &[(f64, f64); 4], p: (f64, f64)) -> bool {
    let s: Vec<f64> = (0..4).map(|i| cross(q[i], q[(i + 1) % 4], p)).collect();
    s.iter().all(|&v| v >= 0.0) || s.iter().all(|&v| v <= 0.0)
}

/// Finds the page quadrilateral on a photo, if there is a confident one
/// that needs correcting. Corners are in original pixels.
pub fn find_page_quad(img: &Gray) -> Option<[(f64, f64); 4]> {
    let factor = img.width.max(img.height).div_ceil(WORK_LONG_EDGE).max(1);
    let small = img.downscale(factor);
    let edges = sobel(&small);
    let mut hist = [0u64; 256];
    for &v in &edges.data {
        hist[v as usize] += 1;
    }
    let t = otsu_threshold_histogram(&hist).max(12);
    let mask = Binary {
        width: small.width,
        height: small.height,
        data: edges.data.iter().map(|&v| (v > t) as u8).collect(),
    };
    let comps = connected_components(&mask);
    let (sw, sh) = (small.width as f64, small.height as f64);
    let candidate = (0..comps.len())
        .filter(|&i| {
            let c = &comps.components[i];
            c.width() as f64 >= 0.4 * sw && c.height() as f64 >= 0.4 * sh
        })
        .max_by_key(|&i| {
            comps.components[i].width() as u64 * comps.components[i].height() as u64
        })?;
    let mut pts = Vec::new();
    for r in comps.runs_of(candidate) {
        pts.push((r.x0 as f64, r.y as f64));
        pts.push((r.x1 as f64, r.y as f64));
        pts.push((r.x0 as f64, r.y as f64 + 1.0));
        pts.push((r.x1 as f64, r.y as f64 + 1.0));
    }
    let hull = convex_hull(pts);
    let hull_area = polygon_area(&hull);
    let quad = best_quad(&hull)?;
    let quad_area = polygon_area(&quad);
    if quad_area < 0.92 * hull_area || quad_area < 0.25 * sw * sh {
        return None;
    }
    // The page must be brighter than what surrounds it.
    let (mut inside, mut n_in, mut outside, mut n_out) = (0u64, 0u64, 0u64, 0u64);
    for y in 0..small.height {
        for x in 0..small.width {
            let v = small.get(x, y) as u64;
            if point_in_quad(&quad, (x as f64 + 0.5, y as f64 + 0.5)) {
                inside += v;
                n_in += 1;
            } else {
                outside += v;
                n_out += 1;
            }
        }
    }
    if n_out < (0.03 * sw * sh) as u64 || n_in == 0 || (inside / n_in) < (outside / n_out) + 25 {
        return None;
    }
    if corner_angles_deviation(&quad) < 1.0 {
        return None;
    }
    // The Sobel response straddles the page edge, so the hull runs about a
    // work pixel outside the paper: pull each corner 1.5 work pixels in
    // (along the diagonal to the centroid) so no surface is rectified in.
    let (cx, cy) = (
        quad.iter().map(|p| p.0).sum::<f64>() / 4.0,
        quad.iter().map(|p| p.1).sum::<f64>() / 4.0,
    );
    let inset = 1.5 * std::f64::consts::SQRT_2;
    let f = factor as f64;
    Some(quad.map(|(x, y)| {
        let d = (cx - x).hypot(cy - y).max(1e-9);
        (
            (x + (cx - x) / d * inset) * f,
            (y + (cy - y) / d * inset) * f,
        )
    }))
}

/// Rectifies the page in a photo, or `None` when no confident page quad
/// needs correcting.
pub fn correct_perspective(img: &Gray) -> Option<PerspectiveCorrection> {
    let quad = find_page_quad(img)?;
    Some(warp_quad(img, quad))
}

/// Warps the quadrilateral `quad` (TL, TR, BR, BL on `img`) to an upright
/// rectangle sized by its longer opposite edges.
pub fn warp_quad(img: &Gray, quad: [(f64, f64); 4]) -> PerspectiveCorrection {
    let d = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1);
    let w = d(quad[0], quad[1])
        .max(d(quad[3], quad[2]))
        .round()
        .max(1.0) as u32;
    let h = d(quad[0], quad[3])
        .max(d(quad[1], quad[2]))
        .round()
        .max(1.0) as u32;
    let rect = [
        (0.0, 0.0),
        (w as f64, 0.0),
        (w as f64, h as f64),
        (0.0, h as f64),
    ];
    let hm = Homography::from_points(rect, quad).unwrap_or(Homography {
        m: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
    });
    let mut data = vec![255u8; w as usize * h as usize];
    data.par_chunks_mut(w as usize)
        .enumerate()
        .for_each(|(v, row)| {
            for (u, out) in row.iter_mut().enumerate() {
                let (x, y) = hm.apply(u as f64 + 0.5, v as f64 + 0.5);
                *out = img.sample_bilinear(x - 0.5, y - 0.5, 255);
            }
        });
    PerspectiveCorrection {
        image: Gray {
            width: w,
            height: h,
            data,
        },
        to_original: hm,
        quad,
        original_size: (img.width, img.height),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(quad: [(f64, f64); 4]) -> Gray {
        let (w, h) = (800u32, 1000u32);
        let mut g = Gray::filled(w, h, 70);
        for y in 0..h {
            for x in 0..w {
                if point_in_quad(&quad, (x as f64 + 0.5, y as f64 + 0.5)) {
                    g.set(x, y, 235);
                }
            }
        }
        g
    }

    #[test]
    fn a_tilted_page_is_found_and_rectified() {
        let truth = [(120.0, 90.0), (690.0, 140.0), (650.0, 900.0), (80.0, 860.0)];
        let g = photo(truth);
        let q = find_page_quad(&g).expect("quad");
        for i in 0..4 {
            let e = (q[i].0 - truth[i].0).hypot(q[i].1 - truth[i].1);
            assert!(e < 8.0, "corner {i}: {:?} vs {:?}", q[i], truth[i]);
        }
        let c = warp_quad(&g, q);
        // The rectified page is (almost) all paper.
        let bright =
            c.image.data.iter().filter(|&&v| v > 200).count() as f64 / c.image.data.len() as f64;
        assert!(bright > 0.97, "{bright}");
        let (x, y) = c.to_original.apply(0.0, 0.0);
        assert!((x - q[0].0).abs() < 1e-6 && (y - q[0].1).abs() < 1e-6);
    }

    #[test]
    fn upright_scans_and_plain_pages_are_left_alone() {
        let upright = photo([
            (100.0, 100.0),
            (700.0, 100.0),
            (700.0, 900.0),
            (100.0, 900.0),
        ]);
        assert!(find_page_quad(&upright).is_none());
        let mut white = Gray::new(800, 1000);
        for y in 200..800 {
            for x in 200..600 {
                if x == 200 || x == 599 || y == 200 || y == 799 {
                    white.set(x, y, 0);
                }
            }
        }
        assert!(find_page_quad(&white).is_none());
    }
}
