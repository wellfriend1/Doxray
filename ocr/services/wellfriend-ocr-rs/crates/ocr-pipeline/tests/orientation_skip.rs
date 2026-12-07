//! The orientation question (`layout_hint`) is skipped only on a page the
//! geometry found upright on two agreeing cues; every other unsure page is
//! still asked, including a short page lying on its side (see
//! `prepare::upright_by_agreeing_cues` and `prepare::lies_on_its_side` for
//! the measurements behind the rules).

use std::path::PathBuf;

use ocr_eval::synth::{FontLibrary, Layout, SynthScript, generate, script_set};
use ocr_pipeline::PreprocessSettings;
use ocr_pipeline::options::ScriptHint;
use ocr_pipeline::prepare::{
    decided_by_letters_alone, decode_gray, lies_on_its_side, orientation_unsure, prepare,
    upright_by_agreeing_cues,
};

fn golden(name: &str) -> ocr_vision::Gray {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../ocr-eval/golden-example")
        .join(name)
        .join("source.png");
    decode_gray(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn a_clean_upright_page_whose_letters_and_punctuation_agree_is_not_asked_which_way_up_it_is() {
    let settings = PreprocessSettings::default();
    // The invoice: upright, few glyphs, letters and punctuation agreeing.
    // Its nine periods and commas now read cleanly (the dots of its i's
    // no longer pass for marks hanging from the x-height), so it is
    // confident on its own; the rule is exercised on its cues with the
    // confidence held under the threshold, as a smaller sample would be.
    let invoice = golden("inv-0001");
    let page = prepare(&invoice, &settings);
    assert!(!orientation_unsure(&page, &settings));
    let unsure = |f: &dyn Fn(&mut ocr_vision::Orientation)| {
        let mut p = prepare(&invoice, &settings);
        p.orientation_confidence = settings.confirm_orientation_below - 0.2;
        f(p.orientation.as_mut().unwrap());
        p
    };
    let held = unsure(&|_| {});
    assert!(upright_by_agreeing_cues(&held, &settings));
    assert!(!orientation_unsure(&held, &settings));

    // The same cues, one missing or disagreeing: asked again.
    let with = |f: &dyn Fn(&mut ocr_vision::Orientation)| orientation_unsure(&unsure(f), &settings);
    // Punctuation against the letters: the signature of an alphabet whose
    // letters drop more than they rise (Cyrillic read upside down).
    assert!(with(&|o| o.updown.punct_score = -0.5));
    assert!(with(&|o| o.updown.punct_count = 5.0));
    assert!(with(&|o| o.updown.glyph_score = 0.2));
    assert!(with(&|o| o.updown.ink_score = 0.1));
    assert!(with(&|o| o.updown.headline_lines = 3.0));
    assert!(with(&|o| o.vertical_peak = o.horizontal_peak * 0.6));

    // Turned on its side the rule does not hold (it is for pages found
    // upright), and an unsure turned page keeps the question; so does a
    // page with a script hint.
    for turn in [90, 270] {
        let mut turned = prepare(&invoice.rotate90s(turn), &settings);
        assert!(
            !upright_by_agreeing_cues(&turned, &settings),
            "turned {turn}"
        );
        turned.orientation_confidence = settings.confirm_orientation_below - 0.2;
        assert!(orientation_unsure(&turned, &settings), "turned {turn}");
    }
    let hinted = PreprocessSettings {
        script: ScriptHint::Cyrillic,
        ..settings
    };
    assert!(!upright_by_agreeing_cues(
        &prepare(&invoice, &hinted),
        &hinted
    ));

    // Pages measured on a 3x or 4x upscale keep the question whatever
    // their cues say (golden synth-0015 and synth-0023).
    for name in ["synth-0015", "synth-0023"] {
        let p = prepare(&golden(name), &settings);
        assert!(p.scale >= 3, "{name}: scale {}", p.scale);
        assert!(orientation_unsure(&p, &settings), "{name}");
    }
}

#[test]
fn a_short_note_lying_on_its_side_is_asked_which_way_up_it_is() {
    // A two-line Russian note at 100 dpi, turned a quarter: its lines read
    // as two tall "words", so the three-word gate let it be read sideways
    // without asking, although the geometry found its lines running up the
    // page (too unsure to turn it).
    let lib = FontLibrary::load_default();
    let spec = script_set(
        40,
        7,
        100.0,
        &[
            SynthScript::Latin,
            SynthScript::Russian,
            SynthScript::Ukrainian,
            SynthScript::Serbian,
        ],
        &[Layout::Short],
    )[29]
        .clone();
    assert_eq!(spec.script, SynthScript::Russian);
    let note = generate(&spec, &lib).expect("repository fonts cover Cyrillic");
    let settings = PreprocessSettings::default();
    let sideways = prepare(&note.image.rotate90s(90), &settings);
    assert!(
        sideways.layout.word_count < 3,
        "{}",
        sideways.layout.word_count
    );
    assert_eq!(sideways.rotation, 0, "the turn was too unsure to apply");
    assert!(lies_on_its_side(&sideways));
    assert!(orientation_unsure(&sideways, &settings));

    // Upright, or turned and applied, it does not lie on its side; a
    // blank page has nothing to judge by.
    assert!(!lies_on_its_side(&prepare(&note.image, &settings)));
    let blank = ocr_vision::Gray {
        width: 827,
        height: 1169,
        data: vec![255; 827 * 1169],
    };
    let blank = prepare(&blank, &settings);
    assert!(!lies_on_its_side(&blank) && !orientation_unsure(&blank, &settings));
}

#[test]
fn an_answer_from_the_letters_alone_is_asked_unless_a_hint_rules_out_upside_down_cyrillic() {
    // A plain lowercase Russian word list with no punctuation at 200 dpi:
    // its letters alone decide, confidently and the wrong way whichever way
    // up it lies (lowercase Cyrillic drops below the line more than it
    // rises; turned over, it rises like Latin).
    let lib = FontLibrary::load_default();
    let spec = script_set(
        36,
        21,
        200.0,
        &[
            SynthScript::Russian,
            SynthScript::Ukrainian,
            SynthScript::Serbian,
        ],
        &[Layout::WordList, Layout::WordTable, Layout::LabelForm],
    )[0]
    .clone();
    assert_eq!(
        (spec.script, spec.layout),
        (SynthScript::Russian, Layout::WordList)
    );
    let list = generate(&spec, &lib).expect("repository fonts cover Cyrillic");
    let settings = PreprocessSettings::default();
    for turn in [0u16, 180] {
        let page = prepare(&list.image.rotate90s(turn), &settings);
        let want = (360 - turn) % 360;
        assert_ne!(page.rotation, want, "turned {turn}: the letters mislead");
        assert!(
            page.orientation_confidence >= settings.confirm_orientation_below,
            "turned {turn}: {}",
            page.orientation_confidence
        );
        assert!(decided_by_letters_alone(&page, &settings));
        assert!(orientation_unsure(&page, &settings), "turned {turn}");

        // A Cyrillic hint reads the letters the right way round.
        let cyrillic = PreprocessSettings {
            script: ScriptHint::Cyrillic,
            ..settings
        };
        let hinted = prepare(&list.image.rotate90s(turn), &cyrillic);
        assert_eq!(hinted.rotation, want, "turned {turn}, Cyrillic hint");
        assert!(!decided_by_letters_alone(&hinted, &cyrillic));
        // A Latin-only hint rules out Cyrillic: not asked for this reason.
        let latin = PreprocessSettings {
            script: ScriptHint::Latin,
            ..settings
        };
        assert!(!decided_by_letters_alone(
            &prepare(&list.image.rotate90s(turn), &latin),
            &latin
        ));
        // A threshold of 0 still never asks.
        let never = PreprocessSettings {
            confirm_orientation_below: 0.0,
            ..settings
        };
        assert!(!orientation_unsure(&page, &never));
    }

    // Punctuation that confirms the letters keeps a clean page unasked:
    // the golden invoice (nine agreeing marks).
    let invoice = prepare(&golden("inv-0001"), &settings);
    assert!(!decided_by_letters_alone(&invoice, &settings));
    assert!(!orientation_unsure(&invoice, &settings));
}

#[test]
fn a_page_with_ink_the_geometry_cannot_orient_is_asked_unless_it_is_blank() {
    // Pages under three words whose turn the geometry cannot measure: a
    // two-line note at 50 dpi (no line axis found) and a word list at 100
    // dpi lying on its side (its columns read as two tall words, its axis
    // unclear). Both were read as they lay, wrong, without asking.
    let lib = FontLibrary::load_default();
    let note = script_set(
        40,
        7,
        50.0,
        &[
            SynthScript::Latin,
            SynthScript::Russian,
            SynthScript::Ukrainian,
            SynthScript::Serbian,
        ],
        &[Layout::Short],
    )[24]
        .clone();
    let list = script_set(
        24,
        23,
        100.0,
        &[
            SynthScript::Russian,
            SynthScript::Ukrainian,
            SynthScript::Serbian,
        ],
        &[Layout::WordList],
    )[13]
        .clone();
    let settings = PreprocessSettings::default();
    for spec in [note, list] {
        assert_eq!(spec.rotation(), 0, "{spec:?}");
        let page = generate(&spec, &lib).expect("repository fonts");
        let sideways = prepare(&page.image.rotate90s(90), &settings);
        let what = format!("{:?} {:?} @{}", spec.script, spec.layout, spec.dpi);
        assert!(sideways.layout.word_count < 3, "{what}");
        assert!(!lies_on_its_side(&sideways), "{what}");
        assert_ne!(
            sideways.rotation, 270,
            "{what}: the geometry found the turn"
        );
        assert!(orientation_unsure(&sideways, &settings), "{what}");
        // A threshold of 0 still never asks.
        let never = PreprocessSettings {
            confirm_orientation_below: 0.0,
            ..settings
        };
        assert!(!orientation_unsure(&sideways, &never), "{what}");
    }

    // Blank pages stay unasked. Triage (`check_blank`, the same test the
    // rule uses) returns them before the question; a white page that
    // reaches the question is still not asked.
    let white = ocr_vision::Gray {
        width: 827,
        height: 1169,
        data: vec![255; 827 * 1169],
    };
    for turn in [0u16, 90] {
        let p = prepare(&white.rotate90s(turn), &settings);
        assert!(!orientation_unsure(&p, &settings), "white turned {turn}");
    }
    // Shaded noisy paper: blank to triage, so never asked.
    let mut s = 7u64;
    let mut noisy = ocr_vision::Gray::new(850, 1100);
    for y in 0..1100u32 {
        for x in 0..850u32 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            let base = 250.0 - 80.0 * (x as f64 / 850.0) * (y as f64 / 1100.0);
            let n = (s % 25) as f64 - 12.0;
            noisy.set(x, y, (base + n).clamp(0.0, 255.0) as u8);
        }
    }
    assert!(ocr_vision::check_blank(&noisy).blank);
}
