//! Contact sheet of a learned writer's real samples (debugging aid).
//!   dump_lib <bed dir> <writer k> <out.pgm> <labels.txt>
use std::fs;
use wellfriendpdf_handwriting::concat::*;
use wellfriendpdf_handwriting::image::*;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let d = format!("{}/w{}", a[1], a[2]);
    let train = Gray::from_pgm(&fs::read(format!("{d}/train.pgm")).unwrap()).unwrap();
    let mut lines = vec![];
    for l in fs::read_to_string(format!("{d}/train.txt")).unwrap().lines() {
        let mut it = l.splitn(5, ' ');
        let n: Vec<usize> = (0..4).map(|_| it.next().unwrap().parse().unwrap()).collect();
        let text = it.next().unwrap().to_string();
        lines.push((train.crop(n[0], n[1].saturating_sub(4), n[2], n[3] + 8), text));
    }
    let lib = Library::learn(&lines).unwrap();
    let xh = lib.xh;
    let (tw, th) = ((3.0 * xh) as usize, (4.4 * xh) as usize);
    let real: Vec<&Sample> = lib.samples.iter().filter(|s| s.real).collect();
    let cols = 16;
    let rows = (real.len() + cols - 1) / cols;
    let mut sheet = Gray::new(cols * tw, rows * th, 1.0);
    let mut labels = String::new();
    let mut qs = String::new();
    for (i, s) in real.iter().enumerate() {
        let (cx, cy) = ((i % cols) * tw, (i / cols) * th);
        let (ox, base) = ((0.5 * xh) as isize, (3.0 * xh) as isize);
        for y in 0..th {
            sheet.set(cx + (ox as usize).min(tw - 1), cy + y, 0.8);
            let rx = (ox as f32 + s.cutw) as usize;
            if rx < tw {
                sheet.set(cx + rx, cy + y, 0.8);
            }
        }
        for y in 0..s.h {
            for x in 0..s.w {
                let px = ox + (s.ox as isize) + x as isize;
                let py = base + (s.oy as isize) + y as isize;
                if px >= 0 && py >= 0 && (px as usize) < tw && (py as usize) < th {
                    let v = s.a[y * s.w + x] as f32 / 255.0;
                    let cur = sheet.get(cx + px as usize, cy + py as usize);
                    sheet.set(cx + px as usize, cy + py as usize, cur * (1.0 - v) + 0.05 * v);
                }
            }
        }
        labels.push(s.ch);
        qs.push_str(&format!("{}:{:.2} ", s.ch, s.quality));
        if (i + 1) % cols == 0 {
            labels.push('\n');
        }
    }
    fs::write(&a[3], sheet.to_pgm()).unwrap();
    fs::write(&a[4], labels).unwrap();
    println!("{qs}");
    println!("{} real samples, {}x{} tiles, xh {:.1}, wordextra {:.1} bearing {:.1}", real.len(), tw, th, xh, lib.word_extra, lib.bearing);
}
