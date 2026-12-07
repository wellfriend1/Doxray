//! Text set in the document's own font (`addSourceText`).
//!
//! The editor normally draws added text with an embedded library font. When
//! the page already carries a font that fits the surrounding style (a
//! handwriting font, a Type 3 font made of vector strokes, a subset of the
//! document's typeface) the new text can be set from the *same glyph
//! procedures*, so it matches the original exactly: same strokes, same
//! slant, same weight. This module lays text out with that font's own
//! widths and writes ordinary `Tj` operators that reference the page's font
//! object; nothing is embedded, nothing is rasterised.
//!
//! Supported: Type 3 fonts and simple (single-byte) Type 1 / TrueType fonts
//! whose character codes can be mapped back to Unicode (from `ToUnicode`, or
//! `Encoding` with `Differences`, or WinAnsi/MacRoman/Standard for ASCII and
//! Latin-1). Composite (Type 0 / CID) fonts are refused: edit those in place
//! (`replaceText`) or use `addText`. Every character must exist in the font;
//! otherwise the operation is refused naming the missing characters, so a
//! document never receives a blank box where a glyph was meant to be.
//!
//! For handwriting, `jitter` (0..=1) varies each glyph's baseline, size and
//! slant by a small deterministic amount (seeded), so repeated letters do
//! not look stamped. It is variation of the document's own glyphs, not
//! synthesis of new handwriting.

use std::collections::{BTreeMap, BTreeSet};

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat};

use crate::error::EditorError;
use crate::fonts::page_resources;
use crate::ops::{Align, Rect, Rgb};
use crate::overlay;

fn refused(code: &str, message: impl Into<String>) -> EditorError {
    EditorError::new(code, message)
}

/// One drawable character of the source font.
#[derive(Debug, Clone, Copy)]
struct Glyph {
    code: u8,
    /// Advance in text space for font size 1.
    advance: f64,
}

/// A page font reduced to what text layout needs.
#[derive(Debug)]
pub(crate) struct SourceFace {
    glyphs: BTreeMap<char, Glyph>,
    /// Ascent as a fraction of the font size.
    ascent: f64,
    space: f64,
}

fn number(object: &Object) -> Option<f64> {
    match object {
        Object::Integer(value) => Some(*value as f64),
        Object::Real(value) => Some(f64::from(*value)),
        _ => None,
    }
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

fn name_of(object: &Object) -> Option<String> {
    object.as_name().ok().map(|n| String::from_utf8_lossy(n).into_owned())
}

/// Glyph names that are not a single character or `uniXXXX`.
fn glyph_name_char(name: &str) -> Option<char> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Some(c);
    }
    if let Some(hex) = name.strip_prefix("uni").filter(|h| h.len() >= 4 && h.is_char_boundary(4)) {
        return u32::from_str_radix(&hex[..4], 16).ok().and_then(char::from_u32);
    }
    if let Some(hex) = name.strip_prefix('u').filter(|h| (4..=6).contains(&h.len())) {
        return u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
    }
    Some(match name {
        "space" => ' ',
        "exclam" => '!',
        "quotedbl" => '"',
        "numbersign" => '#',
        "dollar" => '$',
        "percent" => '%',
        "ampersand" => '&',
        "quotesingle" => '\'',
        "parenleft" => '(',
        "parenright" => ')',
        "asterisk" => '*',
        "plus" => '+',
        "comma" => ',',
        "hyphen" | "minus" => '-',
        "period" => '.',
        "slash" => '/',
        "zero" => '0',
        "one" => '1',
        "two" => '2',
        "three" => '3',
        "four" => '4',
        "five" => '5',
        "six" => '6',
        "seven" => '7',
        "eight" => '8',
        "nine" => '9',
        "colon" => ':',
        "semicolon" => ';',
        "less" => '<',
        "equal" => '=',
        "greater" => '>',
        "question" => '?',
        "at" => '@',
        "bracketleft" => '[',
        "backslash" => '\\',
        "bracketright" => ']',
        "asciicircum" => '^',
        "underscore" => '_',
        "grave" => '`',
        "braceleft" => '{',
        "bar" => '|',
        "braceright" => '}',
        "asciitilde" => '~',
        "bullet" => '\u{2022}',
        "endash" => '\u{2013}',
        "emdash" => '\u{2014}',
        "quoteleft" => '\u{2018}',
        "quoteright" => '\u{2019}',
        "quotedblleft" => '\u{201C}',
        "quotedblright" => '\u{201D}',
        _ => return None,
    })
}

fn hex_bytes(token: &[u8]) -> Option<Vec<u8>> {
    let digits: Vec<u8> = token.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
    if digits.is_empty() || digits.len() % 2 != 0 {
        return None;
    }
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

fn utf16_string(bytes: &[u8]) -> Option<String> {
    if bytes.len() % 2 != 0 || bytes.is_empty() {
        return None;
    }
    let units: Vec<u16> = bytes.chunks(2).map(|p| u16::from_be_bytes([p[0], p[1]])).collect();
    String::from_utf16(&units).ok()
}

fn code_value(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 4 {
        return None;
    }
    Some(bytes.iter().fold(0u32, |acc, b| (acc << 8) | u32::from(*b)))
}

/// `code -> text` from a `ToUnicode` CMap (`bfchar` and `bfrange`).
pub(crate) fn parse_to_unicode(cmap: &[u8]) -> BTreeMap<u32, String> {
    // Tokens: hex strings `<..>` and the `[` / `]` of an array destination.
    #[derive(Debug)]
    enum Token {
        Hex(Vec<u8>),
        Open,
        Close,
        Word(String),
    }
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < cmap.len() {
        match cmap[i] {
            b'<' if cmap.get(i + 1) != Some(&b'<') => {
                let end = cmap[i + 1..].iter().position(|b| *b == b'>').map(|p| i + 1 + p);
                let Some(end) = end else { break };
                tokens.push(match hex_bytes(&cmap[i + 1..end]) {
                    Some(bytes) => Token::Hex(bytes),
                    None => Token::Word(String::new()),
                });
                i = end + 1;
            }
            b'[' => {
                tokens.push(Token::Open);
                i += 1;
            }
            b']' => {
                tokens.push(Token::Close);
                i += 1;
            }
            b if b.is_ascii_alphabetic() => {
                let end = cmap[i..].iter().position(|c| !c.is_ascii_alphanumeric()).map_or(cmap.len(), |p| i + p);
                tokens.push(Token::Word(String::from_utf8_lossy(&cmap[i..end]).into_owned()));
                i = end;
            }
            _ => i += 1,
        }
    }
    let mut map = BTreeMap::new();
    let mut k = 0;
    while k < tokens.len() {
        match &tokens[k] {
            Token::Word(word) if word == "beginbfchar" => {
                k += 1;
                while let (Some(Token::Hex(src)), Some(Token::Hex(dst))) = (tokens.get(k), tokens.get(k + 1)) {
                    if let (Some(code), Some(text)) = (code_value(src), utf16_string(dst)) {
                        map.insert(code, text);
                    }
                    k += 2;
                }
            }
            Token::Word(word) if word == "beginbfrange" => {
                k += 1;
                loop {
                    let (Some(Token::Hex(lo)), Some(Token::Hex(hi))) = (tokens.get(k), tokens.get(k + 1)) else { break };
                    let (Some(lo), Some(hi)) = (code_value(lo), code_value(hi)) else { break };
                    match tokens.get(k + 2) {
                        Some(Token::Hex(dst)) => {
                            if let Some(first) = utf16_string(dst) {
                                let scalars: Vec<char> = first.chars().collect();
                                if scalars.len() == 1 && hi >= lo && hi - lo < 65536 {
                                    for (n, code) in (lo..=hi).enumerate() {
                                        if let Some(c) = char::from_u32(u32::from(scalars[0]) + n as u32) {
                                            map.insert(code, c.to_string());
                                        }
                                    }
                                } else if hi == lo {
                                    map.insert(lo, first);
                                }
                            }
                            k += 3;
                        }
                        Some(Token::Open) => {
                            k += 3;
                            let mut code = lo;
                            while let Some(Token::Hex(dst)) = tokens.get(k) {
                                if let Some(text) = utf16_string(dst) {
                                    map.insert(code, text);
                                }
                                code += 1;
                                k += 1;
                            }
                            if matches!(tokens.get(k), Some(Token::Close)) {
                                k += 1;
                            }
                        }
                        _ => break,
                    }
                }
            }
            _ => k += 1,
        }
    }
    map
}

/// The Unicode character of a code in a base encoding (ASCII and Latin-1).
fn base_encoding_char(base: &str, code: u32) -> Option<char> {
    match base {
        "WinAnsiEncoding" | "MacRomanEncoding" | "StandardEncoding" | "" => match code {
            32..=126 => char::from_u32(code),
            160..=255 if base == "WinAnsiEncoding" => char::from_u32(code),
            _ => None,
        },
        _ => None,
    }
}

/// Build a [`SourceFace`] from a page font resource (`/F1`) of `page`.
pub(crate) fn source_face(document: &Document, page: ObjectId, resource: &str) -> Result<(SourceFace, Object), EditorError> {
    let resources = page_resources(document, page)
        .ok_or_else(|| refused("EDITOR_FONT_UNAVAILABLE", "the page has no resources"))?;
    let fonts = resources
        .get(b"Font")
        .ok()
        .and_then(|f| dict(document, f))
        .ok_or_else(|| refused("EDITOR_FONT_UNAVAILABLE", "the page has no fonts"))?;
    let entry = fonts
        .get(resource.as_bytes())
        .map_err(|_| refused("EDITOR_FONT_UNAVAILABLE", format!("the page has no font resource {resource}")))?;
    let font = dict(document, entry)
        .ok_or_else(|| refused("EDITOR_FONT_UNAVAILABLE", format!("font resource {resource} is not a font dictionary")))?;
    let subtype = font.get(b"Subtype").ok().and_then(name_of).unwrap_or_default();
    if subtype == "Type0" || subtype == "CIDFontType0" || subtype == "CIDFontType2" {
        return Err(refused(
            "EDITOR_FONT_NOT_REUSABLE",
            "composite (CID) fonts cannot be reused for new text; edit the existing text in place or use a library font",
        ));
    }
    let type3 = subtype == "Type3";

    // Code -> character.
    let mut chars: BTreeMap<u32, char> = BTreeMap::new();
    if let Some(stream) = font.get(b"ToUnicode").ok().and_then(|t| resolve(document, t)).and_then(|o| o.as_stream().ok()) {
        let plain = stream.decompressed_content().unwrap_or_else(|_| stream.content.clone());
        for (code, text) in parse_to_unicode(&plain) {
            let mut it = text.chars();
            if let (Some(c), None) = (it.next(), it.next()) {
                chars.entry(code).or_insert(c);
            }
        }
    }
    let encoding = font.get(b"Encoding").ok().and_then(|e| resolve(document, e));
    let mut base_name = String::new();
    let mut differences: BTreeMap<u32, String> = BTreeMap::new();
    match encoding {
        Some(Object::Name(n)) => base_name = String::from_utf8_lossy(n).into_owned(),
        Some(Object::Dictionary(d)) => {
            if let Some(b) = d.get(b"BaseEncoding").ok().and_then(name_of) {
                base_name = b;
            }
            if let Some(Object::Array(items)) = d.get(b"Differences").ok().and_then(|x| resolve(document, x)) {
                let mut code = 0u32;
                for item in items {
                    match item {
                        Object::Integer(n) => code = (*n).max(0) as u32,
                        Object::Name(n) => {
                            differences.insert(code, String::from_utf8_lossy(n).into_owned());
                            code += 1;
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
    let first_char = font.get(b"FirstChar").ok().and_then(number).unwrap_or(0.0) as i64;
    let last_char = font.get(b"LastChar").ok().and_then(number).map_or(255, |v| v as i64);
    let widths: Vec<f64> = font
        .get(b"Widths")
        .ok()
        .and_then(|w| resolve(document, w))
        .and_then(|w| w.as_array().ok())
        .map(|items| items.iter().map(|o| resolve(document, o).and_then(number).unwrap_or(0.0)).collect())
        .unwrap_or_default();
    let descriptor = font.get(b"FontDescriptor").ok().and_then(|d| dict(document, d));
    let missing_width = descriptor.and_then(|d| d.get(b"MissingWidth").ok()).and_then(number).unwrap_or(0.0);

    // Width scale: glyph space -> text space (per font size 1).
    let scale = if type3 {
        font.get(b"FontMatrix")
            .ok()
            .and_then(|m| resolve(document, m))
            .and_then(|m| m.as_array().ok())
            .and_then(|m| m.first())
            .and_then(number)
            .filter(|a| *a > 0.0)
            .unwrap_or(0.001)
    } else {
        0.001
    };
    let char_procs: BTreeSet<String> = if type3 {
        font.get(b"CharProcs")
            .ok()
            .and_then(|c| dict(document, c))
            .map(|c| c.iter().map(|(k, _)| String::from_utf8_lossy(k).into_owned()).collect())
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };

    let mut glyphs: BTreeMap<char, Glyph> = BTreeMap::new();
    for code in 0u32..=255 {
        let named = differences.get(&code);
        let from_name = named.and_then(|n| glyph_name_char(n));
        let ch = chars
            .get(&code)
            .copied()
            .or(from_name)
            .or_else(|| if named.is_none() { base_encoding_char(&base_name, code) } else { None });
        let Some(ch) = ch else { continue };
        // A Type 3 glyph exists only when it has a procedure.
        if type3 {
            match named {
                Some(n) if char_procs.contains(n) => {}
                _ => continue,
            }
        }
        let index = code as i64 - first_char;
        let width = if code as i64 >= first_char && code as i64 <= last_char && (index as usize) < widths.len() {
            widths[index as usize]
        } else {
            missing_width
        };
        if width <= 0.0 && !ch.is_whitespace() {
            continue;
        }
        glyphs.entry(ch).or_insert(Glyph { code: code as u8, advance: width * scale });
    }
    if glyphs.is_empty() {
        return Err(refused(
            "EDITOR_FONT_NOT_REUSABLE",
            format!("the characters of font {resource} cannot be mapped to text (no ToUnicode or usable Encoding)"),
        ));
    }
    let space = glyphs.get(&' ').map_or_else(
        || {
            let average: f64 = glyphs.values().map(|g| g.advance).sum::<f64>() / glyphs.len() as f64;
            (average * 0.6).clamp(0.2, 0.4)
        },
        |g| g.advance,
    );
    let ascent = descriptor
        .and_then(|d| d.get(b"Ascent").ok())
        .and_then(number)
        .map(|a| (a / 1000.0).clamp(0.5, 1.1))
        .unwrap_or(0.8);
    Ok((SourceFace { glyphs, ascent, space }, entry.clone()))
}

fn color_operation(color: &Rgb) -> Operation {
    let r = |v: f64| Object::Real(v as f32);
    match color {
        Rgb::Rgb { r: red, g, b } => Operation::new("rg", vec![r(*red), r(*g), r(*b)]),
        Rgb::Cmyk { c, m, y, k } => Operation::new("k", vec![r(*c), r(*m), r(*y), r(*k)]),
        other => {
            let [red, g, b] = other.approximate_rgb();
            Operation::new("rg", vec![r(red), r(g), r(b)])
        }
    }
}

/// Which characters of `text` the page font `resource` cannot draw, or why
/// it cannot be reused at all (the editor shows this before it offers the font).
pub fn coverage(input: &[u8], page: u32, resource: &str, text: &str) -> Result<Vec<char>, EditorError> {
    let document = overlay::load(input)?;
    let page = overlay::page_id(&document, page)?;
    let (face, _) = source_face(&document, page, resource)?;
    Ok(missing_chars(&face, text))
}

/// One line of laid-out text.
#[derive(Debug, PartialEq)]
struct Line {
    text: String,
    width: f64,
}

fn advance(face: &SourceFace, c: char, size: f64) -> f64 {
    if c == ' ' {
        face.space * size
    } else {
        face.glyphs.get(&c).map_or(0.0, |g| g.advance * size)
    }
}

fn measure(face: &SourceFace, text: &str, size: f64) -> f64 {
    text.chars().map(|c| advance(face, c, size)).sum()
}

/// Greedy wrap at word boundaries; a word wider than the box is cut by
/// character. Hard newlines are kept.
fn wrap(face: &SourceFace, text: &str, size: f64, width: f64) -> Vec<Line> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut current = String::new();
        let mut current_width = 0.0;
        for word in paragraph.split(' ') {
            let word_width = measure(face, word, size);
            let gap = if current.is_empty() { 0.0 } else { face.space * size };
            if !current.is_empty() && current_width + gap + word_width > width {
                lines.push(Line { text: std::mem::take(&mut current), width: current_width });
                current_width = 0.0;
            }
            if word_width > width {
                // Cut the long word by character.
                for c in word.chars() {
                    let w = advance(face, c, size);
                    if !current.is_empty() && current_width + w > width {
                        lines.push(Line { text: std::mem::take(&mut current), width: current_width });
                        current_width = 0.0;
                    }
                    current.push(c);
                    current_width += w;
                }
            } else {
                if !current.is_empty() {
                    current.push(' ');
                    current_width += face.space * size;
                }
                current.push_str(word);
                current_width += word_width;
            }
        }
        lines.push(Line { text: current, width: current_width });
    }
    lines
}

/// Deterministic pseudo-random value in -1..1 for glyph `index`.
fn variation(seed: u64, index: u64, channel: u64) -> f64 {
    let mut x = seed ^ index.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ channel.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    (x >> 11) as f64 / (1u64 << 52) as f64 - 1.0
}

/// What `addSourceText` needs, gathered from the operation.
pub(crate) struct SourceText<'a> {
    pub page: u32,
    pub rect: Rect,
    pub text: &'a str,
    pub resource: &'a str,
    pub size: f64,
    pub color: Rgb,
    pub align: Align,
    pub line_height: f64,
    pub jitter: f64,
    pub seed: u64,
    pub allow_overflow: bool,
}

/// The characters of `text` the face cannot draw.
pub(crate) fn missing_chars(face: &SourceFace, text: &str) -> Vec<char> {
    let mut missing: Vec<char> = text
        .chars()
        .filter(|c| *c != '\n' && *c != ' ' && !face.glyphs.contains_key(c))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    missing.sort_unstable();
    missing
}

pub(crate) fn add(input: &[u8], item: &SourceText<'_>, report: &mut crate::apply::OperationReport) -> Result<Vec<u8>, EditorError> {
    let mut document = overlay::load(input)?;
    let page = overlay::page_id(&document, item.page)?;
    let (face, font_entry) = source_face(&document, page, item.resource)?;
    let missing = missing_chars(&face, item.text);
    if !missing.is_empty() {
        let shown: String = missing.iter().take(12).collect();
        return Err(refused(
            "EDITOR_FONT_GLYPH_MISSING",
            format!("font {} has no glyph for: {shown}", item.resource),
        ));
    }
    let size = item.size;
    let lines = wrap(&face, item.text, size, item.rect.width);
    let pitch = size * item.line_height;
    let needed = size * face.ascent + pitch * (lines.len().saturating_sub(1)) as f64 + size * 0.25;
    if needed > item.rect.height + 0.01 && !item.allow_overflow {
        return Err(refused(
            "EDITOR_TEXT_OVERFLOW",
            format!("the text needs {needed:.1} pt of height but the box has {:.1} pt", item.rect.height),
        ));
    }
    if lines.iter().any(|l| l.width > item.rect.width + 0.01) && !item.allow_overflow {
        return Err(refused("EDITOR_TEXT_OVERFLOW", "a word is wider than the box"));
    }

    // The page's font under a fresh name, in a copy of its resources.
    let font_ref: Object = match &font_entry {
        Object::Reference(id) => Object::Reference(*id),
        other => Object::Reference(document.add_object(other.clone())),
    };
    let fresh = format!("WfSrc{}", document.max_id + 1);
    let mut resources = page_resources(&document, page).unwrap_or_default();
    let mut fonts = match resources.get(b"Font") {
        Ok(Object::Dictionary(d)) => d.clone(),
        Ok(Object::Reference(id)) => document.get_dictionary(*id).cloned().unwrap_or_default(),
        _ => Dictionary::new(),
    };
    fonts.set(fresh.as_bytes().to_vec(), font_ref);
    resources.set("Font", Object::Dictionary(fonts));

    let r = |v: f64| Object::Real(v as f32);
    let mut operations = vec![
        Operation::new("q", vec![]),
        color_operation(&item.color),
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec![Object::Name(fresh.as_bytes().to_vec()), r(size)]),
    ];
    let top = item.rect.y + item.rect.height - size * face.ascent;
    let mut glyph_index = 0u64;
    for (n, line) in lines.iter().enumerate() {
        let baseline = top - pitch * n as f64;
        let x0 = match item.align {
            Align::Left => item.rect.x,
            Align::Center => item.rect.x + (item.rect.width - line.width) / 2.0,
            Align::Right => item.rect.x + item.rect.width - line.width,
        };
        if item.jitter <= 0.0 {
            // One run per word: spaces are advanced with a position, so a font
            // without a space glyph still lays out correctly.
            let mut x = x0;
            for (w, word) in line.text.split(' ').enumerate() {
                if w > 0 {
                    x += face.space * size;
                }
                if !word.is_empty() {
                    let bytes: Vec<u8> = word.chars().filter_map(|c| face.glyphs.get(&c).map(|g| g.code)).collect();
                    operations.push(Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), r(x), r(baseline)]));
                    operations.push(Operation::new("Tj", vec![Object::String(bytes, StringFormat::Hexadecimal)]));
                    x += measure(&face, word, size);
                }
            }
        } else {
            let amount = item.jitter.clamp(0.0, 1.0);
            let mut x = x0;
            for c in line.text.chars() {
                glyph_index += 1;
                if c != ' ' {
                    let glyph = face.glyphs[&c];
                    let dy = variation(item.seed, glyph_index, 1) * amount * 0.05 * size;
                    let scale = 1.0 + variation(item.seed, glyph_index, 2) * amount * 0.06;
                    let slant = variation(item.seed, glyph_index, 3) * amount * 0.07; // radians
                    let (sin, cos) = slant.sin_cos();
                    operations.push(Operation::new(
                        "Tm",
                        vec![r(cos * scale), r(sin * scale), r(-sin * scale), r(cos * scale), r(x), r(baseline + dy)],
                    ));
                    operations.push(Operation::new("Tj", vec![Object::String(vec![glyph.code], StringFormat::Hexadecimal)]));
                }
                x += advance(&face, c, size);
            }
        }
    }
    operations.push(Operation::new("ET", vec![]));
    operations.push(Operation::new("Q", vec![]));
    let draw = Content { operations }
        .encode()
        .map_err(|e| refused("EDITOR_WRITE_FAILED", format!("text content could not be encoded: {e}")))?;

    // The page's own content is wrapped in q/Q so nothing leaks into the new text.
    let mut contents: Vec<Object> = Vec::new();
    let before = document.add_object(Stream::new(Dictionary::new(), b"q\n".to_vec()));
    contents.push(Object::Reference(before));
    let existing = document.get_dictionary(page).ok().and_then(|d| d.get(b"Contents").ok().cloned());
    match existing {
        Some(Object::Reference(id)) => match document.get_object(id) {
            Ok(Object::Array(items)) => contents.extend(items.clone()),
            _ => contents.push(Object::Reference(id)),
        },
        Some(Object::Array(items)) => contents.extend(items),
        _ => {}
    }
    let guard = document.add_object(Stream::new(Dictionary::new(), b"Q\n".to_vec()));
    contents.push(Object::Reference(guard));
    let mut after = Stream::new(Dictionary::new(), draw);
    let _ = after.compress();
    let after = document.add_object(after);
    contents.push(Object::Reference(after));
    let page_dictionary = document
        .get_object_mut(page)
        .and_then(Object::as_dict_mut)
        .map_err(|_| refused("EDITOR_OVERLAY_REFUSED", "page dictionary missing"))?;
    page_dictionary.set("Resources", Object::Dictionary(resources));
    page_dictionary.set("Contents", Object::Array(contents));
    report.changed_region = Some([item.rect.x, item.rect.y, item.rect.x + item.rect.width, item.rect.y + item.rect.height]);
    report
        .notes
        .push(format!("Set in the document's own font {}{}.", item.resource, if item.jitter > 0.0 { " with natural variation" } else { "" }));
    overlay::save(&mut document)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_unicode_reads_chars_and_ranges() {
        let cmap = b"/CIDInit begincmap 2 beginbfchar <01> <0041> <02> <0062> endbfchar \
                     1 beginbfrange <10> <12> <0061> endbfrange 1 beginbfrange <20> <21> [<0058> <0059>] endbfrange endcmap";
        let map = parse_to_unicode(cmap);
        assert_eq!(map.get(&1).map(String::as_str), Some("A"));
        assert_eq!(map.get(&2).map(String::as_str), Some("b"));
        assert_eq!(map.get(&0x10).map(String::as_str), Some("a"));
        assert_eq!(map.get(&0x12).map(String::as_str), Some("c"));
        assert_eq!(map.get(&0x21).map(String::as_str), Some("Y"));
    }

    #[test]
    fn glyph_names_resolve() {
        assert_eq!(glyph_name_char("a"), Some('a'));
        assert_eq!(glyph_name_char("uni0041"), Some('A'));
        assert_eq!(glyph_name_char("comma"), Some(','));
        assert_eq!(glyph_name_char("g27"), None);
    }

    fn face() -> SourceFace {
        let mut glyphs = BTreeMap::new();
        for (i, c) in "abcdefgh".chars().enumerate() {
            glyphs.insert(c, Glyph { code: 97 + i as u8, advance: 0.5 });
        }
        SourceFace { glyphs, ascent: 0.8, space: 0.25 }
    }

    #[test]
    fn wrapping_breaks_at_words_and_cuts_long_words() {
        let f = face();
        // size 10: each glyph 5 pt, space 2.5 pt, box 28 pt.
        let lines = wrap(&f, "abc de fgh", 10.0, 28.0);
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["abc de", "fgh"]);
        let cut = wrap(&f, "abcdefgh", 10.0, 20.0);
        assert!(cut.iter().all(|l| l.width <= 20.0 + 1e-9));
        assert_eq!(cut.iter().map(|l| l.text.clone()).collect::<String>(), "abcdefgh");
    }

    #[test]
    fn missing_characters_are_listed() {
        let f = face();
        assert_eq!(missing_chars(&f, "abc z Z\nq"), vec!['Z', 'q', 'z']);
    }

    #[test]
    fn variation_is_deterministic_and_bounded() {
        for i in 0..200 {
            let a = variation(7, i, 1);
            assert_eq!(a, variation(7, i, 1));
            assert!((-1.0..=1.0).contains(&a));
        }
        assert_ne!(variation(7, 1, 1), variation(8, 1, 1));
    }
}
