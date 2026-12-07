//! Edit-integrity gate: replace a word on the training page of each synthetic
//! writer; count changed pixels outside the edit region, leftover old ink
//! after an erase-only pass, and the background texture of the erased
//! region. Writes the edited line strips for the OCR check.
//!   eval_edit <bed dir> <out dir>

use std::fs;
use wellfriendpdf_handwriting::align::*;
use wellfriendpdf_handwriting::analyze::*;
use wellfriendpdf_handwriting::concat::*;
use wellfriendpdf_handwriting::edit::*;
use wellfriendpdf_handwriting::image::*;

fn load(p: &str) -> Gray {
    Gray::from_pgm(&fs::read(p).unwrap()).unwrap()
}

fn std_of(v: &[f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let m = v.iter().sum::<f32>() / v.len() as f32;
    (v.iter().map(|x| (x - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (bed, out) = (&a[1], &a[2]);
    fs::create_dir_all(out).unwrap();
    let edits: [(usize, usize, &str); 2] = [(1, 3, "green"), (2, 2, "tired")];
    let mut report = String::new();
    let (mut total_outside, mut n_edits, mut worst_left) = (0usize, 0usize, 0f32);
    let (mut ratio_sum, mut ratio_n) = (0f32, 0f32);
    for k in 0..10 {
        let d = format!("{bed}/w{k}");
        let train = load(&format!("{d}/train.pgm"));
        let mut lines = vec![];
        let mut boxes = vec![];
        for l in fs::read_to_string(format!("{d}/train.txt")).unwrap().lines() {
            let mut it = l.splitn(5, ' ');
            let n: Vec<usize> = (0..4).map(|_| it.next().unwrap().parse().unwrap()).collect();
            let text = it.next().unwrap().to_string();
            let (cx0, cy0, cx1, cy1) = (n[0], n[1].saturating_sub(4), n[2], n[3] + 8);
            lines.push((train.crop(cx0, cy0, cx1, cy1), text));
            boxes.push((cx0, cy0, cx1, cy1));
        }
        let lib = Library::learn(&lines).expect("learn");
        for (ei, &(li, wi, newword)) in edits.iter().enumerate() {
            let (cx0, cy0, cx1, cy1) = boxes[li];
            let (crop, text) = &lines[li];
            let radius = ((crop.h as f32 * 0.5) as usize).clamp(6, 40);
            let m = adaptive_threshold(crop, radius, 0.08);
            let style = analyze_line_mask(crop, &m).unwrap();
            let lm = line_metrics(&m).unwrap();
            let shear = style.slant_deg.to_radians().tan();
            let al = align_line(&m, text, shear, lm.baseline, lm.xheight, None).unwrap();
            // The wi-th word's cuts.
            let mut idx = 0usize;
            let mut wx = (f32::MAX, f32::MIN);
            for c in &al.cuts {
                if c.word_start && c.ch != '\0' {
                    idx += 1;
                }
                if idx == wi + 1 {
                    wx.0 = wx.0.min(c.x0);
                    wx.1 = wx.1.max(c.x1);
                }
            }
            let old_word = text.split_whitespace().nth(wi).unwrap().to_string();
            let half = 0.25 * lm.xheight;
            let bx = EditBox { x0: (cx0 as f32 + wx.0 - half).max(0.0) as usize, y0: cy0, x1: (cx0 as f32 + wx.1 + half) as usize, y1: cy1, shear, pivot_y: cy0 as f32 + lm.baseline };
            let opt = EditOptions { seed: 5 + k as u64, ..Default::default() };
            let res = edit_region(&train, &bx, newword, &lib, &opt).unwrap();
            let outside = diff_outside(&train, &res.page, &bx);
            total_outside += outside;
            n_edits += 1;
            // Erase-only: how much of the old word's ink is left.
            let er = edit_region(&train, &bx, "", &lib, &opt).unwrap();
            let (bw0, bh0, bw1, bh1) = bx.bounds(train.w, train.h);
            let mut old_px = 0usize;
            let mut left = 0usize;
            let paper = lib.paper;
            let mut bg_new: Vec<f32> = vec![];
            let mut bg_ref: Vec<f32> = vec![];
            for y in bh0..bh1 {
                for x in bw0..bw1 {
                    if !bx.contains(x, y) {
                        continue;
                    }
                    let o = train.get(x, y);
                    if o < paper - 0.25 {
                        old_px += 1;
                        if er.page.get(x, y) < paper - 0.12 {
                            left += 1;
                        }
                    }
                    if o > paper - 0.05 {
                        bg_ref.push(o);
                    }
                    // Erased region texture, where the old ink was (+margin).
                    if o < paper - 0.25 {
                        bg_new.push(er.page.get(x, y));
                    }
                }
            }
            let frac = left as f32 / old_px.max(1) as f32;
            worst_left = worst_left.max(frac);
            let sd_ref = std_of(&bg_ref);
            let sd_new = std_of(&bg_new);
            if sd_ref > 1e-4 {
                ratio_sum += sd_new / sd_ref;
                ratio_n += 1.0;
            }
            // Edited line strip for OCR.
            let strip = res.page.crop(cx0, cy0, cx1, cy1);
            fs::write(format!("{out}/edit_w{k}_{ei}.pgm"), strip.to_pgm()).unwrap();
            let mut exp: Vec<String> = text.split_whitespace().map(|s| s.to_string()).collect();
            exp[wi] = newword.to_string();
            fs::write(format!("{out}/edit_w{k}_{ei}.txt"), format!("{}\n{}\n{}\n", exp.join(" "), old_word, newword)).unwrap();
            report.push_str(&format!(
                "w{k} edit{ei} '{old_word}'->'{newword}': outside diff {outside} px, old-ink left {left}/{old_px} ({:.1}%), shrunk {} clipped {} generated {:?}\n",
                100.0 * frac, res.shrunk, res.clipped, res.generated
            ));
        }
    }
    report.push_str(&format!("TOTAL outside-box changed pixels over {n_edits} edits: {total_outside}; worst leftover old-ink fraction {:.2}%; erased-texture std / paper std = {:.2}\n", 100.0 * worst_left, ratio_sum / ratio_n.max(1.0)));
    fs::write(format!("{out}/edit_report.txt"), &report).unwrap();
    print!("{report}");
}
