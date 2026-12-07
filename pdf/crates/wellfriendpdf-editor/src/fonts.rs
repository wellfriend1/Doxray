//! Font library access and source-font identification.
//!
//! The editor never searches the host for fonts: every face it embeds comes
//! from the caller's library (the browser fetches the self-hosted files; the
//! server reads the same files from its font directory) by id.

use std::collections::BTreeMap;

use lopdf::{Dictionary, Document, Object};
use serde::Serialize;

use crate::ops::valid_font_id;

/// Library fonts by id.
pub trait FontSource {
    fn font_bytes(&self, id: &str) -> Option<Vec<u8>>;
}

/// An in-memory library (the browser registers fetched files here).
#[derive(Default, Clone)]
pub struct MemoryFonts {
    fonts: BTreeMap<String, Vec<u8>>,
}

impl MemoryFonts {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert(&mut self, id: &str, bytes: Vec<u8>) -> bool {
        if !valid_font_id(id) || bytes.is_empty() {
            return false;
        }
        self.fonts.insert(id.to_owned(), bytes);
        true
    }
    pub fn contains(&self, id: &str) -> bool {
        self.fonts.contains_key(id)
    }
}

impl FontSource for MemoryFonts {
    fn font_bytes(&self, id: &str) -> Option<Vec<u8>> {
        self.fonts.get(id).cloned()
    }
}

/// A directory of `<id>.ttf` / `<id>.otf` files (the server's library).
#[cfg(not(target_arch = "wasm32"))]
pub struct DirectoryFonts {
    pub directory: std::path::PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
impl FontSource for DirectoryFonts {
    fn font_bytes(&self, id: &str) -> Option<Vec<u8>> {
        if !valid_font_id(id) {
            return None;
        }
        for extension in ["ttf", "otf"] {
            let path = self.directory.join(format!("{id}.{extension}"));
            if let Ok(metadata) = std::fs::metadata(&path) {
                if metadata.is_file() && metadata.len() <= 64 * 1024 * 1024 {
                    return std::fs::read(path).ok();
                }
            }
        }
        None
    }
}

/// Whether `bytes` has a glyph for every non-whitespace character of `text`.
pub fn covers(bytes: &[u8], text: &str) -> bool {
    let Ok(face) = ttf_parser::Face::parse(bytes, 0) else {
        return false;
    };
    text.chars()
        .filter(|c| !c.is_whitespace())
        .all(|c| face.glyph_index(c).is_some_and(|glyph| glyph.0 != 0))
}

/// Ascender as a fraction of the em (for placing the first baseline).
pub fn ascent_ratio(bytes: &[u8]) -> f64 {
    ttf_parser::Face::parse(bytes, 0)
        .ok()
        .map(|face| {
            let units = f64::from(face.units_per_em().max(1));
            (f64::from(face.ascender()) / units).clamp(0.5, 1.2)
        })
        .unwrap_or(0.8)
}

/// What the editor shows about a page font resource.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceFont {
    pub resource: String,
    pub base_font: String,
    /// Family name without the subset tag and style suffix.
    pub family: String,
    pub subtype: String,
    pub embedded: bool,
    /// A `ABCDEF+` subset tag: only the glyphs the document used are present.
    pub subset: bool,
    pub bold: bool,
    pub italic: bool,
    /// A Type 3 font: its glyphs are vector procedures (handwriting, charts, scans).
    pub type3: bool,
    /// A symbol or dingbat font (Symbol, Wingdings, ZapfDingbats): never substituted
    /// by a text face, because the character codes mean pictures, not letters.
    pub symbolic: bool,
    /// Handwriting or script style (descriptor Script flag or a handwriting name).
    pub handwriting: bool,
    /// Weight 100..900 from the descriptor (`FontWeight`, `ForceBold`, stem width) or the name.
    pub weight: u32,
    /// New text can be set from this font's own glyphs (`addSourceText`): any
    /// simple (single-byte) or Type 3 font. Composite (Type 0) fonts are edited in place.
    pub reusable: bool,
    /// The library font that replaces it when the embedded font lacks a glyph.
    pub library_match: Option<LibraryMatch>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryMatch {
    pub font: String,
    /// `exact` (same family), `metric` (metric-compatible substitute) or
    /// `similar` (same classification only).
    pub kind: &'static str,
}

fn resolve<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Object> {
    match object {
        Object::Reference(id) => document.get_object(*id).ok(),
        other => Some(other),
    }
}

fn dict<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Dictionary> {
    resolve(document, object)?.as_dict().ok()
}

fn name(dictionary: &Dictionary, key: &[u8]) -> Option<String> {
    dictionary
        .get(key)
        .ok()
        .and_then(|value| value.as_name().ok())
        .map(|value| String::from_utf8_lossy(value).into_owned())
}

/// The page's `/Resources` (own or inherited).
pub fn page_resources(document: &Document, page: lopdf::ObjectId) -> Option<Dictionary> {
    let mut current = document.get_dictionary(page).ok()?;
    for _ in 0..32 {
        if let Ok(resources) = current.get(b"Resources") {
            return dict(document, resources).cloned();
        }
        let parent = current.get(b"Parent").ok()?.as_reference().ok()?;
        current = document.get_dictionary(parent).ok()?;
    }
    None
}

/// The fonts of one page's resources.
pub fn page_fonts(document: &Document, page_number: u32) -> Vec<SourceFont> {
    let Some(page) = document.get_pages().get(&page_number).copied() else {
        return Vec::new();
    };
    let Some(resources) = page_resources(document, page) else {
        return Vec::new();
    };
    let Some(fonts) = resources.get(b"Font").ok().and_then(|f| dict(document, f)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, value) in fonts.iter() {
        let Some(font) = dict(document, value) else {
            continue;
        };
        let base_font = name(font, b"BaseFont").unwrap_or_default();
        let subtype = name(font, b"Subtype").unwrap_or_default();
        let descriptor_owner = if subtype == "Type0" {
            font.get(b"DescendantFonts")
                .ok()
                .and_then(|d| resolve(document, d))
                .and_then(|d| d.as_array().ok())
                .and_then(|a| a.first())
                .and_then(|d| dict(document, d))
        } else {
            Some(font)
        };
        let descriptor = descriptor_owner
            .and_then(|owner| owner.get(b"FontDescriptor").ok())
            .and_then(|d| dict(document, d));
        let embedded = descriptor
            .is_some_and(|d| d.has(b"FontFile") || d.has(b"FontFile2") || d.has(b"FontFile3"));
        let flags = descriptor
            .and_then(|d| d.get(b"Flags").ok())
            .and_then(|f| f.as_i64().ok())
            .unwrap_or(0);
        let subset = base_font.len() > 7
            && base_font.as_bytes()[6] == b'+'
            && base_font.as_bytes()[..6].iter().all(u8::is_ascii_uppercase);
        let plain = if subset {
            &base_font[7..]
        } else {
            base_font.as_str()
        };
        let lower = plain.to_ascii_lowercase();
        let descriptor_number = |key: &[u8]| -> Option<f64> {
            descriptor
                .and_then(|d| d.get(key).ok())
                .and_then(|v| resolve(document, v))
                .and_then(|v| match v {
                    Object::Integer(n) => Some(*n as f64),
                    Object::Real(n) => Some(f64::from(*n)),
                    _ => None,
                })
        };
        let named_weight = if lower.contains("black") || lower.contains("heavy") {
            900
        } else if lower.contains("extrabold") || lower.contains("ultrabold") {
            800
        } else if lower.contains("semibold") || lower.contains("demibold") {
            600
        } else if lower.contains("bold") {
            700
        } else if lower.contains("light") || lower.contains("thin") {
            300
        } else {
            0
        };
        // Descriptor weight first, then the name, the ForceBold flag (bit 19)
        // and a heavy vertical stem (a bold face's StemV is 120 and up).
        let stem_weight = match descriptor_number(b"StemV") {
            Some(v) if v >= 140.0 => 700,
            Some(v) if v >= 115.0 => 600,
            _ => 0,
        };
        let weight = descriptor_number(b"FontWeight")
            .map(|w| w.round().clamp(100.0, 900.0) as u32)
            .filter(|w| *w != 0)
            .or((named_weight != 0).then_some(named_weight))
            .or((flags & 262_144 != 0).then_some(700))
            .or((stem_weight != 0).then_some(stem_weight))
            .unwrap_or(400);
        let bold = weight >= 600;
        let italic = lower.contains("italic")
            || lower.contains("oblique")
            || flags & 64 != 0
            || descriptor_number(b"ItalicAngle").is_some_and(|angle| angle.abs() >= 2.0);
        let type3 = subtype == "Type3";
        let symbolic = is_symbolic_font(&lower);
        let handwriting = is_handwriting_font(&lower, flags);
        let reusable = subtype != "Type0";
        let family = family_of(plain);
        let library_match = if symbolic { None } else { library_match(&family, bold, italic, flags) };
        out.push(SourceFont {
            resource: String::from_utf8_lossy(key).into_owned(),
            base_font,
            family,
            subtype,
            embedded,
            subset,
            bold,
            italic,
            type3,
            symbolic,
            handwriting,
            weight,
            reusable,
            library_match,
        });
    }
    out
}

/// `Calibri-BoldItalic` / `ArialMT,Bold` / `TimesNewRomanPSMT` -> family.
pub fn family_of(base: &str) -> String {
    let mut family = base.split([',', '-']).next().unwrap_or(base).to_owned();
    for suffix in ["PSMT", "MT", "PS"] {
        if family.len() > suffix.len() && family.ends_with(suffix) {
            family.truncate(family.len() - suffix.len());
            break;
        }
    }
    family
}

fn style_suffix(bold: bool, italic: bool) -> &'static str {
    match (bold, italic) {
        (false, false) => "regular",
        (true, false) => "bold",
        (false, true) => "italic",
        (true, true) => "bold-italic",
    }
}

/// Styles the library catalogue has for a family id.
fn available_styles(base: &str) -> &'static [&'static str] {
    match base {
        "dejavu-sans" | "dejavu-serif" | "noto-sans-arabic" | "noto-sans-bengali" | "noto-sans-devanagari" => {
            &["regular", "bold"]
        }
        _ => &["regular", "bold", "italic", "bold-italic"],
    }
}

/// The closest style the library has for `base`: a missing italic falls back
/// to the upright face of the same weight, so the id always names a real file.
pub fn style_for(base: &str, bold: bool, italic: bool) -> &'static str {
    let want = style_suffix(bold, italic);
    let have = available_styles(base);
    if have.contains(&want) {
        want
    } else if bold && have.contains(&"bold") {
        "bold"
    } else {
        "regular"
    }
}

/// Symbol and dingbat fonts: their codes are pictures, so no text face can stand in.
pub fn is_symbolic_font(lower_name: &str) -> bool {
    let key: String = lower_name.chars().filter(char::is_ascii_alphanumeric).collect();
    ["symbol", "wingdings", "webdings", "zapfdingbats", "dingbats", "marlett", "opensymbol", "mtextra"]
        .iter()
        .any(|name| key.starts_with(name) || key.contains(name))
}

/// Handwriting or script style: the descriptor's Script flag (bit 4) or a name.
pub fn is_handwriting_font(lower_name: &str, flags: i64) -> bool {
    flags & 8 != 0
        || [
            "hand", "script", "scrawl", "brush", "cursive", "marker", "chalk", "caveat", "kalam", "dancing",
            "pacifico", "signature", "calligraph", "comicsans", "segoescript", "noteworthy", "journal",
        ]
        .iter()
        .any(|word| lower_name.contains(word))
}

/// Handwriting families a library may carry, in order of preference. The
/// current library has none; when one is added the editor uses it for
/// handwriting text instead of an italic serif.
pub const HANDWRITING_LIBRARY: [&str; 4] = ["caveat", "kalam", "patrick-hand", "indie-flower"];

/// The library id of the first handwriting family `available` knows.
pub fn handwriting_substitute(available: &dyn Fn(&str) -> bool, bold: bool) -> Option<String> {
    HANDWRITING_LIBRARY.iter().find_map(|base| {
        let id = format!("{base}-{}", if bold { "bold" } else { "regular" });
        available(&id).then_some(id)
    })
}

/// Metric-compatible substitutes for the standard 14 and common Office
/// fonts, then same-family library fonts, then a classification fallback.
/// Ids follow the library catalogue (`<family>-<style>`) and always name a
/// style the catalogue has.
pub fn library_match(family: &str, bold: bool, italic: bool, flags: i64) -> Option<LibraryMatch> {
    let key: String = family
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_lowercase)
        .collect();
    let metric = |base: &str| {
        Some(LibraryMatch {
            font: format!("{base}-{}", style_for(base, bold, italic)),
            kind: "metric",
        })
    };
    let exact = |base: &str| {
        Some(LibraryMatch {
            font: format!("{base}-{}", style_for(base, bold, italic)),
            kind: "exact",
        })
    };
    let similar = |base: &str| {
        Some(LibraryMatch {
            font: format!("{base}-{}", style_for(base, bold, italic)),
            kind: "similar",
        })
    };
    match key.as_str() {
        "helvetica" | "arial" | "arialmt" | "helveticaneue" | "liberationsans" | "arimo" => {
            return if key.starts_with("liberation") {
                exact("liberation-sans")
            } else {
                metric("liberation-sans")
            };
        }
        "times" | "timesroman" | "timesnewroman" | "liberationserif" | "tinos" => {
            return if key.starts_with("liberation") {
                exact("liberation-serif")
            } else {
                metric("liberation-serif")
            };
        }
        "courier" | "couriernew" | "liberationmono" | "cousine" => {
            return if key.starts_with("liberation") {
                exact("liberation-mono")
            } else {
                metric("liberation-mono")
            };
        }
        "calibri" | "carlito" => {
            return if key == "carlito" { exact("carlito") } else { metric("carlito") };
        }
        "cambria" | "caladea" => {
            return if key == "caladea" { exact("caladea") } else { metric("caladea") };
        }
        "georgia" | "gelasio" => {
            return if key == "gelasio" { exact("gelasio") } else { metric("gelasio") };
        }
        "verdana" | "tahoma" | "segoeui" | "dejavusans" | "bitstreamverasans" => {
            return if key == "dejavusans" { exact("dejavu-sans") } else { similar("dejavu-sans") };
        }
        _ => {}
    }
    // Most specific prefixes first (`notosansdevanagari` before `notosans`).
    let known = [
        ("notosansdevanagari", "noto-sans-devanagari"),
        ("notosansbengali", "noto-sans-bengali"),
        ("notosansarabic", "noto-sans-arabic"),
        ("roboto", "roboto"),
        ("inter", "inter"),
        ("lato", "lato"),
        ("opensans", "open-sans"),
        ("montserrat", "montserrat"),
        ("ibmplexsans", "ibm-plex-sans"),
        ("ibmplexserif", "ibm-plex-serif"),
        ("ibmplexmono", "ibm-plex-mono"),
        ("sourcesans3", "source-sans-3"),
        ("sourcesanspro", "source-sans-3"),
        ("notosans", "noto-sans"),
        ("notoserif", "noto-serif"),
        ("dejavuserif", "dejavu-serif"),
        ("merriweather", "merriweather"),
        ("sourceserif4", "source-serif-4"),
        ("sourceserifpro", "source-serif-4"),
        ("jetbrainsmono", "jetbrains-mono"),
    ];
    for (prefix, base) in known {
        if key.starts_with(prefix) {
            return exact(base);
        }
    }
    // Monospaced and serif families by name when the descriptor flags are missing.
    const MONO_NAMES: [&str; 9] = [
        "consolas", "menlo", "monaco", "lucidaconsole", "sourcecodepro", "firacode", "robotomono", "ubuntumono",
        "andalemono",
    ];
    const SERIF_NAMES: [&str; 14] = [
        "garamond", "palatino", "bookantiqua", "bookman", "centuryschoolbook", "caslon", "baskerville", "didot",
        "bodoni", "minion", "constantia", "timesten", "sabon", "utopia",
    ];
    if MONO_NAMES.iter().any(|name| key.contains(name)) {
        return similar("ibm-plex-mono");
    }
    if SERIF_NAMES.iter().any(|name| key.contains(name)) {
        return similar("noto-serif");
    }
    // Handwriting: an italic serif is the closest face the library has; a
    // handwriting family wins when the caller's library carries one
    // (`handwriting_substitute`).
    if flags & 8 != 0 {
        return Some(LibraryMatch {
            font: format!("gelasio-{}", style_for("gelasio", bold, true)),
            kind: "similar",
        });
    }
    // PDF font flags: bit 1 fixed pitch, bit 2 serif.
    let base = if flags & 1 != 0 {
        "liberation-mono"
    } else if flags & 2 != 0 {
        "noto-serif"
    } else {
        "noto-sans"
    };
    similar(base)
}

/// The fallback faces tried, in order, for characters the chosen font cannot
/// draw: general Latin and symbols first, then the scripts the library covers.
pub const FALLBACK_CHAIN: [&str; 7] = [
    "noto-sans-regular",
    "noto-sans-devanagari-regular",
    "noto-sans-bengali-regular",
    "noto-sans-arabic-regular",
    "dejavu-sans-regular",
    "noto-serif-regular",
    "liberation-sans-regular",
];

/// Library fonts a text needs beyond its main font, by script (so a browser
/// can fetch them before it applies the operation).
pub fn script_fallbacks_for(text: &str) -> Vec<&'static str> {
    fn add(out: &mut Vec<&'static str>, id: &'static str) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    let mut out = Vec::new();
    for c in text.chars() {
        match c as u32 {
            0x0900..=0x097F | 0xA8E0..=0xA8FF => add(&mut out, "noto-sans-devanagari-regular"),
            0x0980..=0x09FF => add(&mut out, "noto-sans-bengali-regular"),
            0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
                add(&mut out, "noto-sans-arabic-regular")
            }
            _ => {}
        }
    }
    out.push("noto-sans-regular");
    out.push("dejavu-sans-regular");
    out
}

/// The faces a text needs after its main font, and what no face can draw.
#[derive(Debug, Default)]
pub struct FallbackPlan {
    pub extras: Vec<(String, Vec<u8>)>,
    pub unresolved: Vec<char>,
}

impl FallbackPlan {
    /// Ids of the extra faces, for the editor's notes.
    pub fn ids(&self) -> Vec<&str> {
        self.extras.iter().map(|(id, _)| id.as_str()).collect()
    }
}

fn uncovered(bytes: &[u8], chars: &[char]) -> Vec<char> {
    let Ok(face) = ttf_parser::Face::parse(bytes, 0) else {
        return chars.to_vec();
    };
    chars
        .iter()
        .copied()
        .filter(|c| !face.glyph_index(*c).is_some_and(|glyph| glyph.0 != 0))
        .collect()
}

/// Which extra library faces draw the characters `primary` lacks. Each round
/// takes the face that covers most of what is still missing (script faces are
/// tried before the general ones), so a text that mixes Latin and Devanagari
/// is set in the main font plus the Devanagari face, not left as boxes.
pub fn fallback_plan(fonts: &dyn FontSource, primary_id: &str, primary: &[u8], text: &str) -> FallbackPlan {
    let wanted: std::collections::BTreeSet<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    let mut missing = uncovered(primary, &wanted.into_iter().collect::<Vec<_>>());
    let mut plan = FallbackPlan::default();
    if missing.is_empty() {
        return plan;
    }
    let mut candidates: Vec<&str> = script_fallbacks_for(text);
    for id in FALLBACK_CHAIN {
        if !candidates.contains(&id) {
            candidates.push(id);
        }
    }
    candidates.retain(|id| *id != primary_id);
    while !missing.is_empty() {
        let mut best: Option<(usize, &str, Vec<u8>)> = None;
        for id in &candidates {
            if plan.extras.iter().any(|(used, _)| used == id) {
                continue;
            }
            let Some(bytes) = fonts.font_bytes(id) else { continue };
            let covered = missing.len() - uncovered(&bytes, &missing).len();
            if covered > 0 && best.as_ref().map_or(true, |(most, _, _)| covered > *most) {
                best = Some((covered, id, bytes));
            }
        }
        let Some((_, id, bytes)) = best else { break };
        missing = uncovered(&bytes, &missing);
        plan.extras.push((id.to_owned(), bytes));
    }
    plan.unresolved = missing;
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_always_name_a_real_catalogue_file() {
        assert_eq!(style_for("dejavu-sans", false, true), "regular");
        assert_eq!(style_for("dejavu-sans", true, true), "bold");
        assert_eq!(style_for("noto-sans-arabic", false, true), "regular");
        assert_eq!(style_for("lato", true, true), "bold-italic");
        let verdana = library_match("Verdana", false, true, 0).unwrap();
        assert_eq!(verdana.font, "dejavu-sans-regular");
    }

    #[test]
    fn script_fonts_match_before_the_general_noto_family() {
        let m = library_match("NotoSansDevanagari", true, false, 0).unwrap();
        assert_eq!(m.font, "noto-sans-devanagari-bold");
        assert_eq!(m.kind, "exact");
        let m = library_match("NotoSans", false, true, 0).unwrap();
        assert_eq!(m.font, "noto-sans-italic");
    }

    #[test]
    fn handwriting_serif_and_mono_names_are_recognised() {
        assert!(is_handwriting_font("segoescript", 0));
        assert!(is_handwriting_font("anything", 8));
        assert!(!is_handwriting_font("arial", 32));
        let hand = library_match("Mystery", false, false, 8).unwrap();
        assert_eq!(hand.font, "gelasio-italic");
        assert_eq!(library_match("Garamond", false, false, 0).unwrap().font, "noto-serif-regular");
        assert_eq!(library_match("Consolas", true, false, 0).unwrap().font, "ibm-plex-mono-bold");
        let available = |id: &str| id == "caveat-regular";
        assert_eq!(handwriting_substitute(&available, false).as_deref(), Some("caveat-regular"));
        assert_eq!(handwriting_substitute(&available, true), None);
    }

    #[test]
    fn symbol_fonts_are_never_substituted() {
        for name in ["symbol", "wingdings-regular", "zapfdingbats", "webdings"] {
            assert!(is_symbolic_font(name), "{name}");
        }
        assert!(!is_symbolic_font("arial"));
    }

    #[test]
    fn scripts_name_the_fonts_a_browser_must_fetch() {
        let ids = script_fallbacks_for("Hello \u{0928}\u{092E}\u{0938}\u{094D}\u{0924}\u{0947} \u{0645}\u{0631}\u{062D}\u{0628}\u{0627}");
        assert_eq!(ids[0], "noto-sans-devanagari-regular");
        assert!(ids.contains(&"noto-sans-arabic-regular"));
        assert!(ids.contains(&"noto-sans-regular"));
    }

    #[test]
    fn fallback_plan_stacks_faces_and_reports_what_nothing_can_draw() {
        const SANS: &[u8] = include_bytes!("../../wellfriendpdf-edit/fonts/LiberationSans-Regular.ttf");
        let mut library = MemoryFonts::new();
        library.insert("liberation-sans-regular", SANS.to_vec());
        // Latin is covered by the main font: no extras, nothing unresolved.
        let plan = fallback_plan(&library, "liberation-sans-regular", SANS, "Plain text");
        assert!(plan.extras.is_empty() && plan.unresolved.is_empty());
        // A CJK character no library face has is reported, never silently dropped.
        let plan = fallback_plan(&library, "liberation-sans-regular", SANS, "Plain \u{4E2D}");
        assert_eq!(plan.unresolved, vec!['\u{4E2D}']);
    }
}
