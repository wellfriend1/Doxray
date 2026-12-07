//! Plain C ABI for the browser (no wasm-bindgen): the host copies bytes into
//! linear memory with `hw_alloc`, calls a function, and reads the answer
//! from the single result buffer (`hw_result_ptr` / `hw_result_len`).
//! Everything is little-endian; see `handwriting.ts` for the wrapper.
//!
//! Packed inputs
//!   learn:  u32 nlines, then per line u32 w, u32 h, u32 textlen, text bytes, w*h gray bytes
//!   edit:   u32 w, u32 h, w*h gray bytes
//! Packed outputs
//!   synth:  u32 w, u32 h, f32 baseline, f32 origin_x, f32 xh, u32 ngen, u32 nuns, ngen+nuns u32 chars, w*h alpha bytes
//!   edit:   u32 w, u32 h, f32 target_xh, u32 flags (1 shrunk, 2 clipped), u32 ngen, u32 nuns, chars, w*h gray bytes
//! Return values: handles are > 0; negative numbers are errors (the message is in the result buffer).

use crate::concat::*;
use crate::edit::*;
use crate::image::Gray;
use crate::safeguards::*;
use std::cell::RefCell;

thread_local! {
    static LIBS: RefCell<Vec<Option<Library>>> = RefCell::new(Vec::new());
    static RESULT: RefCell<Vec<u8>> = RefCell::new(Vec::new());
}

fn set_result(v: Vec<u8>) -> usize {
    let n = v.len();
    RESULT.with(|r| *r.borrow_mut() = v);
    n
}

fn err(msg: &str) -> i32 {
    set_result(msg.as_bytes().to_vec());
    -1
}

#[no_mangle]
pub extern "C" fn hw_alloc(n: usize) -> *mut u8 {
    let mut v: Vec<u8> = Vec::with_capacity(n.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

#[no_mangle]
pub unsafe extern "C" fn hw_free(p: *mut u8, n: usize) {
    drop(Vec::from_raw_parts(p, 0, n.max(1)));
}

#[no_mangle]
pub extern "C" fn hw_result_ptr() -> *const u8 {
    RESULT.with(|r| r.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn hw_result_len() -> usize {
    RESULT.with(|r| r.borrow().len())
}

fn rd32(b: &[u8], p: &mut usize) -> Option<u32> {
    let v = u32::from_le_bytes(b.get(*p..*p + 4)?.try_into().ok()?);
    *p += 4;
    Some(v)
}

fn store(lib: Library) -> i32 {
    LIBS.with(|l| {
        let mut l = l.borrow_mut();
        l.push(Some(lib));
        l.len() as i32
    })
}

fn with_lib<R>(h: i32, f: impl FnOnce(&Library) -> R) -> Option<R> {
    LIBS.with(|l| l.borrow().get((h - 1) as usize).and_then(|x| x.as_ref()).map(f))
}

unsafe fn slice<'a>(p: *const u8, n: usize) -> &'a [u8] {
    std::slice::from_raw_parts(p, n)
}

/// Learns a writer from lines of ink and transcripts. Returns a handle.
#[no_mangle]
pub unsafe extern "C" fn hw_learn(p: *const u8, n: usize) -> i32 {
    let b = slice(p, n);
    let mut c = 0usize;
    let nl = match rd32(b, &mut c) {
        Some(v) => v as usize,
        None => return err("bad input"),
    };
    let mut lines = Vec::new();
    for _ in 0..nl {
        let (w, h, tl) = match (rd32(b, &mut c), rd32(b, &mut c), rd32(b, &mut c)) {
            (Some(w), Some(h), Some(t)) => (w as usize, h as usize, t as usize),
            _ => return err("bad input"),
        };
        let text = match b.get(c..c + tl).and_then(|t| std::str::from_utf8(t).ok()) {
            Some(t) => t.to_string(),
            None => return err("bad transcript"),
        };
        c += tl;
        let px = match b.get(c..c + w * h) {
            Some(x) => x,
            None => return err("bad image"),
        };
        c += w * h;
        let mut g = Gray::new(w, h, 1.0);
        for i in 0..w * h {
            g.d[i] = px[i] as f32 / 255.0;
        }
        lines.push((g, text));
    }
    match Library::learn(&lines) {
        Ok(l) => store(l),
        Err(e) => err(&e),
    }
}

/// Loads a library saved with `hw_save`.
#[no_mangle]
pub unsafe extern "C" fn hw_load(p: *const u8, n: usize) -> i32 {
    match Library::from_bytes(slice(p, n)) {
        Some(l) => store(l),
        None => err("not a handwriting library"),
    }
}

/// Serialises a library into the result buffer; returns its length.
#[no_mangle]
pub extern "C" fn hw_save(h: i32) -> i32 {
    match with_lib(h, |l| l.to_bytes()) {
        Some(v) => set_result(v) as i32,
        None => err("bad handle"),
    }
}

#[no_mangle]
pub extern "C" fn hw_release(h: i32) {
    LIBS.with(|l| {
        if let Some(x) = l.borrow_mut().get_mut((h - 1) as usize) {
            *x = None;
        }
    });
}

/// JSON description of a writer: sample counts, covered characters, metrics.
#[no_mangle]
pub extern "C" fn hw_info(h: i32) -> i32 {
    let s = with_lib(h, |l| {
        let cov: Vec<String> = l.coverage().iter().map(|(c, n)| format!("\"{}\":{}", if *c == '"' || *c == '\\' { '_' } else { *c }, n)).collect();
        format!(
            "{{\"xh\":{:.2},\"slant\":{:.2},\"stroke\":{:.2},\"ink\":{:.3},\"paper\":{:.3},\"samples\":{},\"alignConfidence\":{:.3},\"coverage\":{{{}}}}}",
            l.xh,
            l.slant,
            l.stroke,
            l.ink,
            l.paper,
            l.samples.iter().filter(|s| s.real).count(),
            l.align_confidence,
            cov.join(",")
        )
    });
    match s {
        Some(s) => set_result(s.into_bytes()) as i32,
        None => err("bad handle"),
    }
}

/// Characters of the text the writer has no real sample for, as UTF-8 in the result buffer.
#[no_mangle]
pub unsafe extern "C" fn hw_low_coverage(h: i32, tp: *const u8, tn: usize) -> i32 {
    let text = String::from_utf8_lossy(slice(tp, tn)).to_string();
    match with_lib(h, |l| l.low_coverage(&text)) {
        Some(v) => set_result(v.into_iter().collect::<String>().into_bytes()) as i32,
        None => err("bad handle"),
    }
}

/// Writes a line of text; the result buffer holds the packed alpha image.
/// `size_pct`, `spacing_pct`, `jitter_pct` are percentages (100 = the writer's own). `min_quality_pct` (default 70):
/// samples cut less cleanly than this are replaced by the generative pen; raise it for legibility, lower it for the writer's own shapes.
#[no_mangle]
pub unsafe extern "C" fn hw_synth(h: i32, tp: *const u8, tn: usize, seed: u32, size_pct: u32, spacing_pct: u32, jitter_pct: u32, min_quality_pct: u32) -> i32 {
    let text = String::from_utf8_lossy(slice(tp, tn)).to_string();
    let opt = SynthOptions { size: size_pct as f32 / 100.0, spacing: spacing_pct as f32 / 100.0, jitter: jitter_pct as f32 / 100.0, seed: seed as u64, target_xh: None, min_quality: min_quality_pct as f32 / 100.0 };
    let line = match with_lib(h, |l| synthesize(l, &text, &opt)) {
        Some(l) => l,
        None => return err("bad handle"),
    };
    let mut o = Vec::new();
    o.extend_from_slice(&(line.cov.w as u32).to_le_bytes());
    o.extend_from_slice(&(line.cov.h as u32).to_le_bytes());
    o.extend_from_slice(&line.baseline.to_le_bytes());
    o.extend_from_slice(&line.origin_x.to_le_bytes());
    o.extend_from_slice(&line.xh.to_le_bytes());
    o.extend_from_slice(&(line.generated.len() as u32).to_le_bytes());
    o.extend_from_slice(&(line.unsupported.len() as u32).to_le_bytes());
    for c in line.generated.iter().chain(line.unsupported.iter()) {
        o.extend_from_slice(&(*c as u32).to_le_bytes());
    }
    o.extend(line.cov.a.iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
    set_result(o) as i32
}

/// The writer's pen as vector strokes for a line of text (for vector sources): the result buffer holds
/// f32 width, f32 baseline, f32 pen width, f32 x-height, then the SVG path data (UTF-8).
#[no_mangle]
pub unsafe extern "C" fn hw_vector(h: i32, tp: *const u8, tn: usize, seed: u32) -> i32 {
    let text = String::from_utf8_lossy(slice(tp, tn)).to_string();
    let r = with_lib(h, |l| (crate::vector::text_strokes(&l.hand, &text, seed as u64), l.hand.xh));
    let (ink, xh) = match r {
        Some(v) => v,
        None => return err("bad handle"),
    };
    let mut o = Vec::new();
    for v in [ink.width, ink.baseline, ink.stroke_width, xh] {
        o.extend_from_slice(&v.to_le_bytes());
    }
    o.extend_from_slice(crate::vector::to_svg_path(&ink, 0.0, 0.0, 1.0).as_bytes());
    set_result(o) as i32
}

/// Replaces the ink inside a box of a page (packed gray image) with `text`.
#[no_mangle]
pub unsafe extern "C" fn hw_edit(h: i32, pp: *const u8, pn: usize, x0: u32, y0: u32, x1: u32, y1: u32, shear_milli: i32, pivot_y: u32, tp: *const u8, tn: usize, seed: u32, xh_x100: u32, min_quality_pct: u32) -> i32 {
    let b = slice(pp, pn);
    let mut c = 0usize;
    let (w, hh) = match (rd32(b, &mut c), rd32(b, &mut c)) {
        (Some(w), Some(h)) => (w as usize, h as usize),
        _ => return err("bad page"),
    };
    let px = match b.get(c..c + w * hh) {
        Some(x) => x,
        None => return err("bad page"),
    };
    let mut page = Gray::new(w, hh, 1.0);
    for i in 0..w * hh {
        page.d[i] = px[i] as f32 / 255.0;
    }
    let text = String::from_utf8_lossy(slice(tp, tn)).to_string();
    let bx = EditBox { x0: x0 as usize, y0: y0 as usize, x1: x1 as usize, y1: y1 as usize, shear: shear_milli as f32 / 1000.0, pivot_y: pivot_y as f32 };
    let opt = EditOptions { seed: seed as u64, xheight: if xh_x100 > 0 { Some(xh_x100 as f32 / 100.0) } else { None }, min_quality: min_quality_pct as f32 / 100.0, ..Default::default() };
    let res = match with_lib(h, |l| edit_region(&page, &bx, &text, l, &opt)) {
        Some(Ok(r)) => r,
        Some(Err(e)) => return err(&e),
        None => return err("bad handle"),
    };
    let mut o = Vec::new();
    o.extend_from_slice(&(w as u32).to_le_bytes());
    o.extend_from_slice(&(hh as u32).to_le_bytes());
    o.extend_from_slice(&res.target_xh.to_le_bytes());
    o.extend_from_slice(&((res.shrunk as u32) | ((res.clipped as u32) << 1)).to_le_bytes());
    o.extend_from_slice(&(res.generated.len() as u32).to_le_bytes());
    o.extend_from_slice(&(res.unsupported.len() as u32).to_le_bytes());
    for ch in res.generated.iter().chain(res.unsupported.iter()) {
        o.extend_from_slice(&(*ch as u32).to_le_bytes());
    }
    o.extend(res.page.d.iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
    set_result(o) as i32
}

/// Signature / initials gate. The four strings (field type, annotation
/// subtype, purpose, label) are passed NUL-separated; empty = unknown.
/// Returns 0 when allowed, otherwise a refusal code (1..4) with the message in the result buffer.
#[no_mangle]
pub unsafe extern "C" fn hw_check_context(p: *const u8, n: usize) -> i32 {
    let s = String::from_utf8_lossy(slice(p, n)).to_string();
    let mut it = s.split('\0').map(|x| if x.is_empty() { None } else { Some(x.to_string()) });
    let ctx = RegionContext { field_type: it.next().flatten(), annot_subtype: it.next().flatten(), purpose: it.next().flatten(), label: it.next().flatten() };
    match check_context(&ctx) {
        Ok(()) => 0,
        Err(r) => {
            set_result(format!("{}|{}", r.code(), r.message()).into_bytes());
            match r {
                Refusal::SignatureField => 1,
                Refusal::SignatureAnnotation => 2,
                Refusal::SignaturePurpose => 3,
                Refusal::SignatureLabel => 4,
            }
        }
    }
}
