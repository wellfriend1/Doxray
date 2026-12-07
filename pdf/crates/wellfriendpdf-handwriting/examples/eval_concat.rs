//! Style fidelity and speed of the shipped (concatenative) path against the
//! synthetic test bed; also writes the synthesised lines for the OCR gate.
//!   eval_concat <bed dir> <out dir> [gen]     ("gen" = generative path only)

use std::fs;
use wellfriendpdf_handwriting::analyze::*;
use wellfriendpdf_handwriting::concat::*;
use wellfriendpdf_handwriting::image::*;
use wellfriendpdf_handwriting::synth::*;

fn load(p: &str) -> Gray {
    Gray::from_pgm(&fs::read(p).unwrap()).unwrap()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (bed, out) = (&a[1], &a[2]);
    let gen_only = a.get(3).map(|s| s == "gen").unwrap_or(false);
    fs::create_dir_all(out).unwrap();
    let nw = 10;
    let (mut real_f, mut held_f, mut syn_f): (Vec<Vec<Vec<f32>>>, Vec<Vec<Vec<f32>>>, Vec<Vec<Vec<f32>>>) = (vec![], vec![], vec![]);
    let mut report = String::new();
    let (mut tot_ms, mut tot_chars, mut tot_lines) = (0.0f32, 0usize, 0usize);
    let (mut gen_chars, mut all_chars) = (0usize, 0usize);
    let mut worst_ms = 0.0f32;
    for k in 0..nw {
        let d = format!("{bed}/w{k}");
        let train = load(&format!("{d}/train.pgm"));
        let mut lines = vec![];
        for l in fs::read_to_string(format!("{d}/train.txt")).unwrap().lines() {
            let mut it = l.splitn(5, ' ');
            let n: Vec<usize> = (0..4).map(|_| it.next().unwrap().parse().unwrap()).collect();
            let text = it.next().unwrap().to_string();
            lines.push((train.crop(n[0], n[1].saturating_sub(4), n[2], n[3] + 8), text));
        }
        if let Some(n) = std::env::var("HW_LINES").ok().and_then(|v| v.parse::<usize>().ok()) {
            lines.truncate(n);
        }
        let t0 = std::time::Instant::now();
        let lib = Library::learn(&lines).expect("learn");
        let learn_ms = t0.elapsed().as_millis();
        let bytes = lib.to_bytes();
        let lib2 = Library::from_bytes(&bytes).expect("roundtrip");
        assert_eq!(lib2.samples.iter().filter(|s| s.real).count(), lib.samples.iter().filter(|s| s.real).count());
        let lib = if gen_only { lib } else { lib2 };
        let (mut rf, mut hf, mut sf) = (vec![], vec![], vec![]);
        let (mut sl_r, mut sl_s, mut xh_r, mut xh_s, mut st_r, mut st_s, mut cg_r, mut cg_s, mut n) = (0f32, 0f32, 0f32, 0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
        let real_n = lib.samples.iter().filter(|s| s.real).count();
        for i in 0..6 {
            if let Some(s) = analyze_line(&load(&format!("{d}/extra_{i}.pgm"))) {
                rf.push(features(&s));
            }
            let held = load(&format!("{d}/held_{i}.pgm"));
            let text = fs::read_to_string(format!("{d}/held_{i}.txt")).unwrap().trim().to_string();
            let hs = analyze_line(&held);
            let t1 = std::time::Instant::now();
            let page = if gen_only {
                let r = render_text(&lib.hand, &text, 4242 + i as u64 * 13 + k as u64, None);
                crop_to_ink(&r.canvas, (lib.hand.xh * 0.5) as usize + 2).on_paper(lib.ink, lib.paper)
            } else {
                {
                    let mq: f32 = std::env::var("HW_MINQ").ok().and_then(|v| v.parse().ok()).unwrap_or(0.7);
                    let line = synthesize(&lib, &text, &SynthOptions { seed: 4242 + i as u64 * 13 + k as u64, min_quality: mq, ..Default::default() });
                    gen_chars += line.generated_count;
                    all_chars += line.chosen;
                    line.on_paper(&lib, 77 + i as u64)
                }
            };
            let ms = t1.elapsed().as_secs_f32() * 1000.0;
            tot_ms += ms;
            worst_ms = worst_ms.max(ms);
            tot_chars += text.len();
            tot_lines += 1;
            fs::write(format!("{out}/syn_w{k}_{i}.pgm"), page.to_pgm()).unwrap();
            if let (Some(x), Some(y)) = (hs, analyze_line(&page)) {
                hf.push(features(&x));
                sf.push(features(&y));
                sl_r += x.slant_deg;
                sl_s += y.slant_deg;
                xh_r += x.xheight;
                xh_s += y.xheight;
                st_r += x.stroke / x.xheight;
                st_s += y.stroke / y.xheight;
                cg_r += x.char_gap / x.xheight;
                cg_s += y.char_gap / y.xheight;
                n += 1.0;
            }
        }
        report.push_str(&format!(
            "w{k} learn {learn_ms}ms samples {real_n} conf {:.2} | slant {:.1}/{:.1} | xh {:.1}/{:.1} | stroke/xh {:.3}/{:.3} | gap/xh {:.3}/{:.3}\n",
            lib.align_confidence, sl_r / n, sl_s / n, xh_r / n, xh_s / n, st_r / n, st_s / n, cg_r / n, cg_s / n
        ));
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
    let acc = |v: &Vec<Vec<Vec<f32>>>| -> (usize, usize) {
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
    report.push_str(&format!("writer-id real held-out: {a1}/{t1} = {:.1}%\n", 100.0 * a1 as f32 / t1 as f32));
    report.push_str(&format!("writer-id synthesised:   {a2}/{t2} = {:.1}%\n", 100.0 * a2 as f32 / t2 as f32));
    report.push_str(&format!("synth native: {:.1} ms/line mean, {:.1} ms worst, {:.2} ms/char ({} lines)\n", tot_ms / tot_lines as f32, worst_ms, tot_ms / tot_chars as f32, tot_lines));
    report.push_str(&format!("letters from the generative pen: {gen_chars}/{all_chars} = {:.1}%\n", 100.0 * gen_chars as f32 / all_chars.max(1) as f32));
    fs::write(format!("{out}/style_report.txt"), &report).unwrap();
    print!("{report}");
}
