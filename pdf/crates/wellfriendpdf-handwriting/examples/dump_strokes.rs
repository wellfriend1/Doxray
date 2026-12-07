//! Online-handwriting data for the learned stroke model: for each synthetic
//! writer (hand fitted from the training page) a set of random short texts
//! as pen offsets (units of the hand's x-height; last field 1 = pen lifted).
//!   dump_strokes <bed dir> <out dir> <samples per writer>
use std::fs;
use wellfriendpdf_handwriting::concat::*;
use wellfriendpdf_handwriting::image::*;
use wellfriendpdf_handwriting::vector::*;

const WORDS: &str = "the of and to in is you that it he was for on are as with his they at be this from have or by one had not but what all were when we there can an your which their said if do will each about how up out them then she many some so these would other into has more her two like him see time could no make than first been its who now people my made over did down only way find use may water long little very after words called just where most know get through back much before go good new write our me man too any day same right look think also around another came come work three word must because does part even place well such here take why help put different away again off went old number great tell men say small every found still between name should home big give air line set own under read last never us left end along while might next sound below saw something thought both few those always looked show large often together asked house don't world going want school important until form food keep children feet land side without boy once animals life enough took sometimes four head above kind began almost live page got earth need far hand high year mother light country father let night picture being study second soon story since white ever paper hard near sentence better best across during today however sure knew try told young sun thing whole hear example heard several change answer room sea against top turned learn point city play toward five using himself usually patient doctor medicine tablet fever cough pain rest water review result clinic nurse weeks blood pressure stable allergy follow meals";

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (bed, out) = (&a[1], &a[2]);
    let n: usize = a[3].parse().unwrap();
    fs::create_dir_all(out).unwrap();
    let words: Vec<&str> = WORDS.split_whitespace().filter(|w| w.chars().all(|c| c.is_ascii_lowercase())).collect();
    let mut rng = Rng::new(99);
    let mut hands = String::new();
    for k in 0..10 {
        let d = format!("{bed}/w{k}");
        let train = Gray::from_pgm(&fs::read(format!("{d}/train.pgm")).unwrap()).unwrap();
        let mut lines = vec![];
        for l in fs::read_to_string(format!("{d}/train.txt")).unwrap().lines() {
            let mut it = l.splitn(5, ' ');
            let v: Vec<usize> = (0..4).map(|_| it.next().unwrap().parse().unwrap()).collect();
            lines.push((train.crop(v[0], v[1].saturating_sub(4), v[2], v[3] + 8), it.next().unwrap().to_string()));
        }
        let lib = Library::learn(&lines).unwrap();
        let h = &lib.hand;
        hands.push_str(&format!("{k} {} {} {} {} {} {} {} {} {} {} {} {}\n", h.xh, h.slant, h.width_scale, h.stroke, h.gap_adjust, h.word_gap, h.wobble, h.size_jitter, h.rot_jitter, h.pressure, h.ink_gray, h.join));
        let mut data = String::new();
        for s in 0..n {
            let nw = 2 + (rng.f() * 2.0) as usize;
            let text: Vec<&str> = (0..nw).map(|_| words[(rng.f() * words.len() as f32) as usize % words.len()]).collect();
            let text = text.join(" ");
            let ink = text_strokes(h, &text, 1000 + s as u64 + 7919 * k as u64);
            let mut prev: Option<(f32, f32)> = None;
            let mut seq = String::new();
            for st in &ink.strokes {
                for (i, p) in st.iter().enumerate() {
                    let q = prev.unwrap_or((p.0, p.1));
                    let up = if i + 1 == st.len() { 1 } else { 0 };
                    seq.push_str(&format!("{:.3},{:.3},{} ", (p.0 - q.0) / h.xh, (p.1 - q.1) / h.xh, up));
                    prev = Some(*p);
                }
            }
            data.push_str(&format!("{k}\t{text}\t{}\n", seq.trim_end()));
        }
        fs::write(format!("{out}/train_w{k}.tsv"), data).unwrap();
    }
    fs::write(format!("{out}/hands.txt"), hands).unwrap();
    println!("wrote {} writers x {n} sequences", 10);
}
