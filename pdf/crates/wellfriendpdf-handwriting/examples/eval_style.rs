//! Style fidelity of the generative path against the synthetic test bed:
//! slant, x-height ratio, stroke width and spacing of synthesis vs held-out
//! real text, and a writer-identification check. Usage:
//!   eval_style <bed dir> <out dir>

use std::fs;
use wellfriendpdf_handwriting::analyze::*;
use wellfriendpdf_handwriting::image::*;
use wellfriendpdf_handwriting::synth::*;

fn read_lines(p: &str) -> Vec<(usize, usize, usize, usize, String)> {
    fs::read_to_string(p)
        .unwrap()
        .lines()
        .map(|l| {
            let mut it = l.splitn(5, ' ');
            let a: Vec<usize> = (0..4).map(|_| it.next().unwrap().parse().unwrap()).collect();
            (a[0], a[1], a[2], a[3], it.next().unwrap().to_string())
        })
        .collect()
}

fn load(p: &str) -> Gray {
    Gray::from_pgm(&fs::read(p).unwrap()).unwrap()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let bed = &args[1];
    let out = &args[2];
    fs::create_dir_all(out).unwrap();
    let nw = 10;
    let mut real_feat: Vec<Vec<Vec<f32>>> = vec![]; // [writer][line] extra real lines (classifier training)
    let mut held_feat: Vec<Vec<Vec<f32>>> = vec![]; // held real lines
    let mut syn_feat: Vec<Vec<Vec<f32>>> = vec![];
    let mut report = String::new();
    let mut texts: Vec<String> = vec![];
    for k in 0..nw {
        let d = format!("{bed}/w{k}");
        // Learn from the training page.
        let train = load(&format!("{d}/train.pgm"));
        let mut styles = vec![];
        for (x0, y0, x1, y1, _t) in read_lines(&format!("{d}/train.txt")) {
            let crop = train.crop(x0, y0.saturating_sub(4), x1, y1 + 8);
            if let Some(s) = analyze_line(&crop) {
                styles.push(s);
            }
        }
        let target = average_styles(&styles).expect("no style");
        let t0 = std::time::Instant::now();
        let hand = fit_hand(&target, 5);
        let fit_ms = t0.elapsed().as_millis();
        // Real extra/held lines and synthesised held lines.
        let mut rf = vec![];
        let mut hf = vec![];
        let mut sf = vec![];
        let (mut sl_r, mut sl_s, mut xh_r, mut xh_s, mut st_r, mut st_s, mut cg_r, mut cg_s) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let mut n = 0.0f32;
        for i in 0..6 {
            let extra = load(&format!("{d}/extra_{i}.pgm"));
            if let Some(s) = analyze_line(&extra) {
                rf.push(features(&s));
            }
            let held = load(&format!("{d}/held_{i}.pgm"));
            let text = fs::read_to_string(format!("{d}/held_{i}.txt")).unwrap().trim().to_string();
            if k == 0 {
                texts.push(text.clone());
            }
            let hs = analyze_line(&held);
            let t1 = std::time::Instant::now();
            let r = render_text(&hand, &text, 4242 + i as u64 * 13 + k as u64, None);
            let cv = crop_to_ink(&r.canvas, (hand.xh * 0.5) as usize + 2);
            let page = cv.on_paper(hand.ink_gray, target.paper_gray);
            let render_ms = t1.elapsed().as_secs_f32() * 1000.0;
            fs::write(format!("{out}/syn_w{k}_{i}.pgm"), page.to_pgm()).unwrap();
            let ss = analyze_line(&page);
            if let (Some(a), Some(b)) = (&hs, &ss) {
                hf.push(features(a));
                sf.push(features(b));
                sl_r += a.slant_deg;
                sl_s += b.slant_deg;
                xh_r += a.xheight;
                xh_s += b.xheight;
                st_r += a.stroke / a.xheight;
                st_s += b.stroke / b.xheight;
                cg_r += a.char_gap / a.xheight;
                cg_s += b.char_gap / b.xheight;
                n += 1.0;
            }
            if i == 0 {
                report.push_str(&format!("w{k} fit {fit_ms} ms, line render {render_ms:.1} ms\n"));
            }
        }
        report.push_str(&format!(
            "w{k} slant real {:.1} syn {:.1} | xh real {:.1} syn {:.1} | stroke/xh real {:.3} syn {:.3} | gap/xh real {:.3} syn {:.3} | hand slant {:.1} ws {:.2} join {:.1} gap {:.1}\n",
            sl_r / n, sl_s / n, xh_r / n, xh_s / n, st_r / n, st_s / n, cg_r / n, cg_s / n, hand.slant, hand.width_scale, hand.join, hand.gap_adjust
        ));
        real_feat.push(rf);
        held_feat.push(hf);
        syn_feat.push(sf);
    }
    // Writer identification: nearest centroid on features standardised by the
    // between-writer spread; trained on `extra` real lines only.
    let dim = real_feat[0][0].len();
    let mut cen = vec![vec![0f32; dim]; nw];
    for k in 0..nw {
        for f in &real_feat[k] {
            for j in 0..dim {
                cen[k][j] += f[j] / real_feat[k].len() as f32;
            }
        }
    }
    let mut sd = vec![0f32; dim];
    for j in 0..dim {
        let m = cen.iter().map(|c| c[j]).sum::<f32>() / nw as f32;
        sd[j] = (cen.iter().map(|c| (c[j] - m) * (c[j] - m)).sum::<f32>() / nw as f32).sqrt().max(1e-3);
    }
    let classify = |f: &Vec<f32>| -> usize {
        let mut best = (f32::MAX, 0);
        for k in 0..nw {
            let d: f32 = (0..dim).map(|j| ((f[j] - cen[k][j]) / sd[j]).powi(2)).sum();
            if d < best.0 {
                best = (d, k);
            }
        }
        best.1
    };
    let acc = |feats: &Vec<Vec<Vec<f32>>>| -> (usize, usize) {
        let mut ok = 0;
        let mut tot = 0;
        for k in 0..nw {
            for f in &feats[k] {
                tot += 1;
                if classify(f) == k {
                    ok += 1;
                }
            }
        }
        (ok, tot)
    };
    let (a_ok, a_tot) = acc(&held_feat);
    let (b_ok, b_tot) = acc(&syn_feat);
    report.push_str(&format!("writer-id real held-out lines: {a_ok}/{a_tot} = {:.1}%\n", 100.0 * a_ok as f32 / a_tot as f32));
    report.push_str(&format!("writer-id synthesised lines:   {b_ok}/{b_tot} = {:.1}%\n", 100.0 * b_ok as f32 / b_tot as f32));
    fs::write(format!("{out}/texts.txt"), texts.join("\n")).unwrap();
    fs::write(format!("{out}/style_report.txt"), &report).unwrap();
    print!("{report}");
}
