//! Style fidelity and writer-ID of any set of synthesised line images
//! (`<dir>/<prefix>_w{k}_{i}.pgm`) against the test bed's real lines.
//!   eval_dir <bed dir> <img dir> <prefix>
use std::fs;
use wellfriendpdf_handwriting::analyze::*;
use wellfriendpdf_handwriting::image::*;

fn load(p: &str) -> Option<Gray> {
    Gray::from_pgm(&fs::read(p).ok()?)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (bed, dir, prefix) = (&a[1], &a[2], &a[3]);
    let nw = 10;
    let (mut real_f, mut held_f, mut syn_f): (Vec<Vec<Vec<f32>>>, Vec<Vec<Vec<f32>>>, Vec<Vec<Vec<f32>>>) = (vec![], vec![], vec![]);
    let mut sums = [0f32; 8];
    let mut n = 0f32;
    for k in 0..nw {
        let (mut rf, mut hf, mut sf) = (vec![], vec![], vec![]);
        for i in 0..6 {
            if let Some(s) = load(&format!("{bed}/w{k}/extra_{i}.pgm")).and_then(|g| analyze_line(&g)) {
                rf.push(features(&s));
            }
            let h = load(&format!("{bed}/w{k}/held_{i}.pgm")).and_then(|g| analyze_line(&g));
            let s = load(&format!("{dir}/{prefix}_w{k}_{i}.pgm")).and_then(|g| analyze_line(&g));
            if let (Some(x), Some(y)) = (h, s) {
                hf.push(features(&x));
                sf.push(features(&y));
                let v = [x.slant_deg, y.slant_deg, x.xheight, y.xheight, x.stroke / x.xheight, y.stroke / y.xheight, x.char_gap / x.xheight, y.char_gap / y.xheight];
                for j in 0..8 {
                    sums[j] += v[j];
                }
                n += 1.0;
            }
        }
        real_f.push(rf);
        held_f.push(hf);
        syn_f.push(sf);
    }
    let dim = real_f[0][0].len();
    let mut cen = vec![vec![0f32; dim]; nw];
    for k in 0..nw {
        for f in &real_f[k] {
            for j in 0..dim {
                cen[k][j] += f[j] / real_f[k].len() as f32;
            }
        }
    }
    let mut sd = vec![0f32; dim];
    for j in 0..dim {
        let m = cen.iter().map(|c| c[j]).sum::<f32>() / nw as f32;
        sd[j] = (cen.iter().map(|c| (c[j] - m).powi(2)).sum::<f32>() / nw as f32).sqrt().max(1e-3);
    }
    let classify = |f: &Vec<f32>| -> usize {
        let mut b = (f32::MAX, 0);
        for k in 0..nw {
            let d: f32 = (0..dim).map(|j| ((f[j] - cen[k][j]) / sd[j]).powi(2)).sum();
            if d < b.0 {
                b = (d, k);
            }
        }
        b.1
    };
    let acc = |v: &Vec<Vec<Vec<f32>>>| {
        let (mut ok, mut t) = (0, 0);
        for k in 0..nw {
            for f in &v[k] {
                t += 1;
                if classify(f) == k {
                    ok += 1;
                }
            }
        }
        (ok, t)
    };
    let (a1, t1) = acc(&held_f);
    let (a2, t2) = acc(&syn_f);
    println!("{prefix}: lines {n:.0}; mean real/syn: slant {:.1}/{:.1} xh {:.1}/{:.1} stroke/xh {:.3}/{:.3} gap/xh {:.3}/{:.3}", sums[0] / n, sums[1] / n, sums[2] / n, sums[3] / n, sums[4] / n, sums[5] / n, sums[6] / n, sums[7] / n);
    println!("{prefix}: writer-id real {a1}/{t1}, synthesised {a2}/{t2} = {:.1}%", 100.0 * a2 as f32 / t2.max(1) as f32);
}
