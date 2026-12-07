//! The orientation question on Cyrillic pages (the Cyrillic synthetic set:
//! pure Russian prose, Ukrainian and Serbian mixed with Latin words and
//! digits, every layout and a short note, at 200, 100 and 50 dpi, each page
//! turned four ways). Lowercase Cyrillic read upside down rises like
//! Latin, so its letters alone point the wrong way; only its baseline
//! punctuation tells, and a page the cues cannot settle must go to the
//! model (`layout_hint`). Prints the questions asked per resolution
//! (`cargo test -p ocr-eval --test orientation_cyrillic -- --nocapture`).

use ocr_eval::synth::{FontLibrary, Layout, SynthScript, generate, script_set};
use ocr_pipeline::PreprocessSettings;
use ocr_pipeline::prepare::{orientation_unsure, prepare};
use rayon::prelude::*;

struct Outcome {
    page: String,
    turn: u16,
    asked: bool,
    applied: u16,
    want: u16,
    /// The rising and dropping letters (30 or more) agree with each other
    /// and point the wrong way along the right line axis.
    letters_wrong: bool,
}

const CYRILLIC: [SynthScript; 3] = [
    SynthScript::Russian,
    SynthScript::Ukrainian,
    SynthScript::Serbian,
];

fn outcomes(dpi: f64) -> Vec<Outcome> {
    outcomes_of(script_set(
        18,
        1,
        dpi,
        &CYRILLIC,
        &[
            Layout::SingleColumn,
            Layout::TwoColumns,
            Layout::RuledTable,
            Layout::BorderlessTable,
            Layout::Form,
            Layout::Short,
        ],
    ))
}

fn outcomes_of(specs: Vec<ocr_eval::synth::SynthSpec>) -> Vec<Outcome> {
    let lib = FontLibrary::load_default();
    let settings = PreprocessSettings::default();
    specs
        .par_iter()
        .enumerate()
        .flat_map(|(i, spec)| {
            let p = generate(spec, &lib).expect("the repository's fonts cover Cyrillic");
            let base = (360 - spec.rotation()) % 360;
            let name = format!("{:?} {} {:?}", spec.script, i + 1, spec.layout);
            [0u16, 90, 180, 270]
                .into_par_iter()
                .map(|turn| {
                    let page = prepare(&p.image.rotate90s(turn), &settings);
                    let want = (base + 360 - turn) % 360;
                    let o = page.orientation.expect("measured");
                    let e = o.updown;
                    let rot_up = if o.rotation.is_multiple_of(180) {
                        0
                    } else {
                        90
                    };
                    let letters_up = e.ink_score > 0.0 && e.glyph_score > 0.0;
                    let letters_down = e.ink_score < 0.0 && e.glyph_score < 0.0;
                    Outcome {
                        page: name.clone(),
                        turn,
                        asked: orientation_unsure(&page, &settings),
                        applied: page.rotation,
                        want,
                        letters_wrong: o.rotation % 180 == want % 180
                            && e.glyph_count >= 30.0
                            && ((letters_up && want != rot_up) || (letters_down && want == rot_up)),
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn no_cyrillic_page_is_read_the_wrong_way_up_without_asking_the_model() {
    for dpi in [200.0, 100.0, 50.0] {
        let all = outcomes(dpi);
        let asked = all.iter().filter(|o| o.asked).count();
        let misleading = all.iter().filter(|o| o.letters_wrong).count();
        println!(
            "Cyrillic @{dpi}: {asked} of {} page turns asked; letters point the wrong way on {misleading}",
            all.len()
        );
        for o in &all {
            assert!(
                o.asked || o.applied == o.want,
                "@{dpi} {} turned {}: read at {} without asking, upright needs {}",
                o.page,
                o.turn,
                o.applied,
                o.want
            );
        }
        if dpi == 200.0 {
            // The set keeps the hard case: pure Russian read upside down,
            // whose letters alone say it is upright.
            assert!(misleading >= 2, "{misleading}");
        }
    }
}

#[test]
fn no_punctuation_free_cyrillic_page_is_read_the_wrong_way_up_without_asking_the_model() {
    // Word lists, word tables and label forms with no punctuation at all:
    // nothing but the letters tells which way up they are, and lowercase
    // Cyrillic turned upside down rises like Latin. They were read the
    // wrong way up (upright lists turned upside down) at up to 1.00
    // confidence without asking.
    for dpi in [200.0, 100.0] {
        let all = outcomes_of(script_set(
            6,
            21,
            dpi,
            &CYRILLIC,
            &[Layout::WordList, Layout::WordTable, Layout::LabelForm],
        ));
        let asked = all.iter().filter(|o| o.asked).count();
        let misleading = all.iter().filter(|o| o.letters_wrong).count();
        println!(
            "punctuation-free Cyrillic @{dpi}: {asked} of {} page turns asked; letters point the wrong way on {misleading}",
            all.len()
        );
        for o in &all {
            assert!(
                o.asked || o.applied == o.want,
                "@{dpi} {} turned {}: read at {} without asking, upright needs {}",
                o.page,
                o.turn,
                o.applied,
                o.want
            );
        }
        if dpi == 200.0 {
            assert!(misleading >= 4, "{misleading}");
        }
    }
}
