//! The orientation evidence of every page of golden-style directories,
//! each page turned 0, 90, 180 and 270 degrees: whether the pipeline asks
//! the model to confirm it (`layout_hint`), the measured turn against the
//! truth's, and the cues. Used to judge a rule for skipping the question:
//!
//! ```text
//! cargo run -p ocr-pipeline --example orientation_cues -- DIR...
//! ```
//!
//! Each DIR holds `source.png` and `expected.json` (the truth's
//! `size.rotation` is the clockwise turn that makes the source upright):
//! the golden example, the standard synthetic sets and the Cyrillic sets
//! (`ocr-eval synth --golden --scripts ru,uk,sr --layouts
//! single,two,ruled,borderless,form,short`, docs/ocr/quality.md §4.1).
//! One line per page and turn: `asked` (with the skip rule), `skip` (the
//! rule `prepare::upright_by_agreeing_cues` holds), `want`, `local`, then
//! the cues.

use ocr_pipeline::PreprocessSettings;
use ocr_pipeline::prepare::{
    decided_by_letters_alone, decode_gray, orientation_unsure, prepare, upright_by_agreeing_cues,
};

fn main() {
    let settings = PreprocessSettings::default();
    for dir in std::env::args().skip(1) {
        let Ok(bytes) = std::fs::read(format!("{dir}/source.png")) else {
            continue;
        };
        let expected: serde_json::Value =
            serde_json::from_slice(&std::fs::read(format!("{dir}/expected.json")).unwrap())
                .unwrap();
        let base = expected[0]["size"]["rotation"].as_u64().unwrap_or(0) as u16;
        let gray = decode_gray(&bytes).unwrap();
        let name = dir.trim_end_matches('/').rsplit('/').next().unwrap();
        for turn in [0u16, 90, 180, 270] {
            let img = gray.rotate90s(turn);
            let want = (base + 360 - turn) % 360;
            let page = prepare(&img, &settings);
            let asked = orientation_unsure(&page, &settings);
            let Some(o) = page.orientation else { continue };
            let e = o.updown;
            println!(
                "{name} turn={turn} asked={} skip={} want={want} local={} conf={:.3} orot={} scale={} words={} hpeak={:.4} vpeak={:.4} ink={:.3}/{:.0} glyph={:.3}/{:.0} dom={:.2} hl={:.2}/{:.0}/{:.2} punct={:.2}/{:.0} corr={} letters_alone={} blank={} textlike={}",
                u8::from(asked),
                u8::from(upright_by_agreeing_cues(&page, &settings)),
                page.rotation,
                page.orientation_confidence,
                o.rotation,
                page.scale,
                page.layout.word_count,
                o.horizontal_peak,
                o.vertical_peak,
                e.ink_score,
                e.ink_weight,
                e.glyph_score,
                e.glyph_count,
                e.dominated_share,
                e.headline_score,
                e.headline_lines,
                e.headline_share,
                e.punct_score,
                e.punct_count,
                u8::from(o.corroborated),
                u8::from(decided_by_letters_alone(&page, &settings)),
                u8::from(ocr_vision::check_blank(&img).blank),
                (0..page.components.len())
                    .filter(|&i| ocr_vision::components::is_text_like(
                        &page.components.components[i],
                        page.components.width,
                        page.components.height
                    ))
                    .count(),
            );
        }
    }
}
