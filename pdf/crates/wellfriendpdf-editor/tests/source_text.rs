//! `addSourceText`: new text set in a font the page already carries.

use serde_json::{json, Value};
use wellfriendpdf_editor::fonts::page_fonts;
use wellfriendpdf_editor::{apply_operations, EditorError, MemoryFonts, OperationList};
use wellfriendpdf_engine::PageTextLayout;

fn type3_pdf() -> Vec<u8> {
    use lopdf::{dictionary, Object, Stream};
    let mut document = lopdf::Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let mut procs = lopdf::Dictionary::new();
    for (index, name) in ["a", "b", "c", "e", "s"].iter().enumerate() {
        let height = 300 + 80 * index;
        let program = format!("500 0 0 0 400 {height} d1 50 0 350 {height} re f");
        procs.set(*name, Object::Reference(document.add_object(Stream::new(lopdf::Dictionary::new(), program.into_bytes()))));
    }
    let differences: Vec<Object> = vec![
        Object::Integer(97),
        Object::Name(b"a".to_vec()),
        Object::Name(b"b".to_vec()),
        Object::Name(b"c".to_vec()),
        Object::Integer(101),
        Object::Name(b"e".to_vec()),
        Object::Integer(115),
        Object::Name(b"s".to_vec()),
    ];
    let font = document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "FontBBox" => vec![0.into(), 0.into(), 1000.into(), 1000.into()],
        "FontMatrix" => vec![0.001.into(), 0.into(), 0.into(), 0.001.into(), 0.into(), 0.into()],
        "CharProcs" => procs,
        "Encoding" => dictionary! { "Type" => "Encoding", "Differences" => differences },
        "FirstChar" => 97,
        "LastChar" => 115,
        "Widths" => (97..=115).map(|_| Object::Integer(500)).collect::<Vec<_>>(),
        "Resources" => lopdf::Dictionary::new(),
    });
    let content = document.add_object(Stream::new(lopdf::Dictionary::new(), b"BT /T3 20 Tf 72 700 Td (cabs aces) Tj ET".to_vec()));
    let page = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "T3" => font } },
        "Contents" => content,
    });
    document.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }));
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    document.trailer.set("Root", catalog);
    let mut out = Vec::new();
    document.save_to(&mut out).unwrap();
    out
}

fn apply(source: &[u8], operation: Value) -> Result<Vec<u8>, EditorError> {
    let list: OperationList = serde_json::from_value(json!({ "version": 1, "operations": [operation] })).unwrap();
    apply_operations(source, &list, &MemoryFonts::new(), false).map(|o| o.bytes)
}

fn op(text: &str, rect_width: f64, jitter: f64, seed: u64) -> Value {
    json!({ "op": "addSourceText", "page": 1, "rect": { "x": 72, "y": 500, "width": rect_width, "height": 120 },
        "text": text, "resource": "T3", "size": 20, "color": { "r": 0, "g": 0, "b": 0.6 },
        "jitter": jitter, "seed": seed })
}

#[test]
fn page_fonts_report_a_reusable_type3_font() {
    let document = lopdf::Document::load_mem(&type3_pdf()).unwrap();
    let fonts = page_fonts(&document, 1);
    let font = fonts.iter().find(|f| f.resource == "T3").expect("T3 listed");
    assert!(font.type3 && font.reusable && !font.symbolic);
}

#[test]
fn new_words_are_set_in_the_documents_own_glyphs_and_the_old_text_survives() {
    let source = type3_pdf();
    let out = apply(&source, op("sea bass", 200.0, 0.0, 1)).unwrap();
    let layout = PageTextLayout::from_bytes(&out, 1).unwrap();
    assert!(layout.text.contains("cabs aces"), "{:?}", layout.text);
    // No space glyph in the font: words are placed by position, so extraction reads them without the blank.
    assert!(layout.text.replace(' ', "").contains("seabass"), "{:?}", layout.text);
    let added: Vec<_> = layout.glyphs.iter().filter(|g| g.font_resource.starts_with("WfSrc")).collect();
    assert!(!added.is_empty(), "the new text uses the page font under a fresh resource name");
    lopdf::Document::load_mem(&out).expect("the result reparses");
}

#[test]
fn jitter_is_seeded_and_changes_the_placement() {
    let source = type3_pdf();
    let plain = apply(&source, op("sea bass", 200.0, 0.0, 1)).unwrap();
    let a = apply(&source, op("sea bass", 200.0, 0.6, 7)).unwrap();
    let again = apply(&source, op("sea bass", 200.0, 0.6, 7)).unwrap();
    let other = apply(&source, op("sea bass", 200.0, 0.6, 8)).unwrap();
    assert_eq!(a, again, "same seed, same bytes");
    assert_ne!(a, plain);
    assert_ne!(a, other);
}

#[test]
fn a_missing_glyph_is_refused_and_an_overflow_needs_permission() {
    let source = type3_pdf();
    let error = apply(&source, op("sea zebra", 200.0, 0.0, 1)).unwrap_err();
    assert_eq!(error.code, "EDITOR_FONT_GLYPH_MISSING", "{error}");
    let error = apply(&source, op("sea bass sea bass sea bass sea bass", 40.0, 0.0, 1)).unwrap_err();
    assert_eq!(error.code, "EDITOR_TEXT_OVERFLOW", "{error}");
    let error = apply(&source, json!({ "op": "addSourceText", "page": 1, "rect": { "x": 0, "y": 0, "width": 10, "height": 10 },
        "text": "a", "resource": "Nope", "size": 12, "color": { "r": 0, "g": 0, "b": 0 } })).unwrap_err();
    assert_eq!(error.code, "EDITOR_FONT_UNAVAILABLE", "{error}");
}

#[test]
fn the_operation_is_validated() {
    let source = type3_pdf();
    let mut bad = op("sea", 200.0, 2.0, 1);
    assert!(apply(&source, bad.clone()).is_err(), "jitter above 1");
    bad["jitter"] = json!(0.0);
    bad["size"] = json!(0.2);
    assert!(apply(&source, bad).is_err(), "size below 1");
}

/// Mixed scripts: Latin text in Liberation Sans with Devanagari words is set
/// with the Devanagari face as a fallback instead of boxes. Skipped where the
/// production font library is not installed.
#[test]
fn mixed_script_text_gets_the_script_fallback_face() {
    let dir = std::path::Path::new("/opt/wellfriend-tools/editor-fonts");
    let (Ok(sans), Ok(deva)) = (
        std::fs::read(dir.join("liberation-sans-regular.ttf")),
        std::fs::read(dir.join("noto-sans-devanagari-regular.ttf")),
    ) else {
        eprintln!("font library not installed: skipped");
        return;
    };
    let mut library = MemoryFonts::new();
    library.insert("liberation-sans-regular", sans);
    library.insert("noto-sans-devanagari-regular", deva);
    let list: OperationList = serde_json::from_value(json!({ "version": 1, "operations": [{
        "op": "addText", "page": 1, "rect": { "x": 72, "y": 500, "width": 300, "height": 80 },
        "text": "Hello \u{928}\u{92E}\u{938}\u{94D}\u{924}\u{947}", "font": "liberation-sans-regular", "size": 16,
        "color": { "r": 0, "g": 0, "b": 0 } }] })).unwrap();
    let outcome = apply_operations(&type3_pdf(), &list, &library, false).unwrap();
    let notes = outcome.reports[0].notes.join(" ");
    assert!(notes.contains("noto-sans-devanagari-regular"), "{notes}");
    assert!(!notes.contains("every fallback"), "{notes}");
    let layout = PageTextLayout::from_bytes(&outcome.bytes, 1).unwrap();
    assert!(layout.text.contains("\u{928}\u{92E}\u{938}\u{94D}\u{924}\u{947}"), "{:?}", layout.text);
}
