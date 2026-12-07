//! The glyph-less CID font every searchable-PDF text layer uses: one
//! Type0 font (Identity-H, 2-byte CIDs) whose descendant CIDFontType2 embeds
//! an empty TrueType program, maps every CID to one invisible glyph that
//! advances half an em (`/DW 500`), and carries a ToUnicode CMap, so any
//! script can be searched, selected and copied without per-script fonts.
//!
//! `glyphless_truetype` and the font object layout are moved from
//! `wellfriend-execution-rs/tools-worker/src/ai/text_layer.rs` (with its
//! byte-exact test). Changes for the OCR engine:
//! - CIDs are Unicode code points for the BMP, so the ToUnicode map is a
//!   few `bfrange` runs; characters outside the BMP get CIDs from the
//!   surrogate block D800–DFFF, which no real character occupies, so no CID
//!   is ever a surrogate half of a pair.
//! - The descriptor's descent is 0.15/0.85 em, so a word set at 0.85 × its
//!   line height with the baseline 0.15 × line height above the line bottom
//!   spans exactly the line box.

use std::collections::BTreeMap;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};

use crate::util::flate;

pub const GLYPHLESS_ADVANCE: u16 = 500; // every CID advances half an em (/DW)
pub const GLYPHLESS_FONT_NAME: &str = "GlyphLessFont";
/// Font size as a share of the line height.
pub const SIZE_OF_LINE: f64 = 0.85;
/// Descent below the baseline as a share of the line height.
pub const DESCENT_OF_LINE: f64 = 0.15;
/// The descriptor's descent in glyph units (negative), from the two shares.
pub fn descent_units() -> f64 {
    -(DESCENT_OF_LINE / SIZE_OF_LINE * 1000.0)
}
/// The CID shown when a character has no CID (U+FFFD).
pub const REPLACEMENT_CID: u16 = 0xFFFD;
const SUPPLEMENTARY_FIRST: u16 = 0xD800;
const SUPPLEMENTARY_LAST: u16 = 0xDFFF;

/// Character → CID assignment for one document, and the CIDs used.
#[derive(Clone, Debug, Default)]
pub struct CidMap {
    supplementary: BTreeMap<char, u16>,
    used: BTreeMap<u16, char>,
}

impl CidMap {
    /// The CID for `c`, recording it as used.
    pub fn cid(&mut self, c: char) -> u16 {
        let code = u32::from(c);
        let cid = if code == 0 {
            0x20
        } else if code <= 0xFFFF {
            code as u16
        } else if let Some(cid) = self.supplementary.get(&c) {
            *cid
        } else {
            let next = SUPPLEMENTARY_FIRST + self.supplementary.len() as u16;
            if next > SUPPLEMENTARY_LAST {
                self.used.insert(REPLACEMENT_CID, '\u{FFFD}');
                return REPLACEMENT_CID;
            }
            self.supplementary.insert(c, next);
            next
        };
        self.used
            .insert(cid, if cid == 0x20 && code == 0 { ' ' } else { c });
        cid
    }

    pub fn is_empty(&self) -> bool {
        self.used.is_empty()
    }

    pub fn used(&self) -> &BTreeMap<u16, char> {
        &self.used
    }
}

/// A minimal glyph-less TrueType program with two empty glyphs: every CID maps to glyph 1, which draws nothing
/// and advances half an em. Only the tables a PDF-embedded TrueType needs.
pub fn glyphless_truetype() -> Vec<u8> {
    fn checksum(data: &[u8]) -> u32 {
        data.chunks(4).fold(0u32, |sum, chunk| {
            let mut word = [0u8; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            sum.wrapping_add(u32::from_be_bytes(word))
        })
    }
    fn be(values: &[(u64, usize)]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|(value, size)| value.to_be_bytes()[8 - size..].to_vec())
            .collect()
    }
    let advance = u64::from(GLYPHLESS_ADVANCE);
    // (value, byte width) per field, in the original struct layouts.
    let head = be(&[
        (0x0001_0000, 4),
        (0x0001_0000, 4),
        (0, 4),
        (0x5F0F_3CF5, 4),
        (0x000B, 2),
        (1000, 2),
        (0, 8),
        (0, 8),
        (0, 2),
        (0, 2),
        (advance, 2),
        (1000, 2),
        (0, 2),
        (3, 2),
        (2, 2),
        (0, 2),
        (0, 2),
    ]);
    let mut hhea_fields = vec![(0x0001_0000, 4), (1000, 2), (0, 2), (0, 2), (advance, 2)];
    hhea_fields.extend([0, 0, advance, 1, 0, 0, 0, 0, 0, 0, 0].map(|v| (v, 2)));
    hhea_fields.push((2, 2));
    let mut maxp_fields = vec![(0x0001_0000, 4)];
    maxp_fields.extend([2, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0].map(|v| (v, 2)));
    // Sorted by tag, as the table directory requires.
    let tables: [(&[u8; 4], Vec<u8>); 6] = [
        (b"glyf", vec![0; 4]),
        (b"head", head),
        (b"hhea", be(&hhea_fields)),
        (b"hmtx", be(&[(advance, 2), (0, 2), (advance, 2), (0, 2)])),
        (b"loca", vec![0; 6]),
        (b"maxp", be(&maxp_fields)),
    ];
    let count = tables.len() as u64;
    let mut font = be(&[
        (0x0001_0000, 4),
        (count, 2),
        (64, 2),
        (2, 2),
        (count * 16 - 64, 2),
    ]);
    let mut offset = font.len() + 16 * tables.len();
    let mut body = Vec::new();
    let mut head_offset = 0;
    for (tag, data) in &tables {
        if *tag == b"head" {
            head_offset = offset;
        }
        font.extend_from_slice(*tag);
        font.extend(be(&[
            (u64::from(checksum(data)), 4),
            (offset as u64, 4),
            (data.len() as u64, 4),
        ]));
        let mut padded = data.clone();
        padded.resize(data.len().div_ceil(4) * 4, 0);
        offset += padded.len();
        body.extend(padded);
    }
    font.extend(body);
    let adjustment = 0xB1B0_AFBAu32.wrapping_sub(checksum(&font));
    font[head_offset + 8..head_offset + 12].copy_from_slice(&adjustment.to_be_bytes());
    font
}

fn utf16_hex(c: char) -> String {
    c.encode_utf16(&mut [0; 2])
        .iter()
        .map(|unit| format!("{unit:04X}"))
        .collect()
}

/// The ToUnicode CMap for the used CIDs: `bfrange` runs for consecutive BMP
/// code points (never crossing a 256-code boundary, as the CMap format
/// requires), `bfchar` for the rest; at most 100 entries per section.
pub fn to_unicode_cmap(used: &BTreeMap<u16, char>) -> Vec<u8> {
    let mut lines: Vec<String> = [
        "/CIDInit /ProcSet findresource begin",
        "12 dict begin",
        "begincmap",
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def",
        "/CMapName /Adobe-Identity-UCS def",
        "/CMapType 2 def",
        "1 begincodespacerange",
        "<0000> <FFFF>",
        "endcodespacerange",
    ]
    .map(str::to_owned)
    .to_vec();
    let mut ranges: Vec<(u16, u16)> = Vec::new();
    let mut chars: Vec<(u16, char)> = Vec::new();
    let identity = |cid: u16, c: char| u32::from(c) == u32::from(cid);
    let entries: Vec<(u16, char)> = used.iter().map(|(k, v)| (*k, *v)).collect();
    let mut i = 0;
    while i < entries.len() {
        let (start, c) = entries[i];
        let mut end = i;
        if identity(start, c) {
            while end + 1 < entries.len() {
                let (next, nc) = entries[end + 1];
                if identity(next, nc) && next == entries[end].0 + 1 && next >> 8 == start >> 8 {
                    end += 1;
                } else {
                    break;
                }
            }
        }
        if end > i {
            ranges.push((start, entries[end].0));
        } else {
            chars.push((start, c));
        }
        i = end + 1;
    }
    for chunk in ranges.chunks(100) {
        lines.push(format!("{} beginbfrange", chunk.len()));
        for (a, b) in chunk {
            lines.push(format!("<{a:04X}> <{b:04X}> <{a:04X}>"));
        }
        lines.push("endbfrange".into());
    }
    for chunk in chars.chunks(100) {
        lines.push(format!("{} beginbfchar", chunk.len()));
        for (cid, c) in chunk {
            lines.push(format!("<{cid:04X}> <{}>", utf16_hex(*c)));
        }
        lines.push("endbfchar".into());
    }
    lines.extend(
        [
            "endcmap",
            "CMapName currentdict /CMap defineresource pop",
            "end",
            "end",
        ]
        .map(str::to_owned),
    );
    (lines.join("\n") + "\n").into_bytes()
}

fn literal(text: &str) -> Object {
    Object::String(text.as_bytes().to_vec(), StringFormat::Literal)
}

fn name(text: &str) -> Object {
    Object::Name(text.as_bytes().to_vec())
}

fn flate_stream(dict: Dictionary, content: &[u8]) -> Stream {
    let mut dict = dict;
    dict.set("Filter", "FlateDecode");
    Stream::new(dict, flate(content)).with_compression(false)
}

/// Adds the Type0 font for the used CIDs and returns its object ID.
pub fn glyphless_font(doc: &mut Document, cids: &CidMap) -> ObjectId {
    let program = glyphless_truetype();
    let mut file_dict = Dictionary::new();
    file_dict.set("Length1", program.len() as i64);
    let font_file = doc.add_object(flate_stream(file_dict, &program));
    let advance = i64::from(GLYPHLESS_ADVANCE);
    let descent = Object::Real(descent_units() as f32);
    let descriptor = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => name(GLYPHLESS_FONT_NAME),
        "Flags" => 5,
        "FontBBox" => vec![0.into(), descent.clone(), advance.into(), 1000.into()],
        "ItalicAngle" => 0,
        "Ascent" => 1000,
        "Descent" => descent,
        "CapHeight" => 1000,
        "StemV" => 80,
        "FontFile2" => font_file,
    });
    let highest = cids.used().keys().next_back().copied().unwrap_or(0);
    let mut map = vec![0u8, 0];
    for _ in 0..highest {
        map.extend_from_slice(&1u16.to_be_bytes());
    }
    let cid_to_gid = doc.add_object(flate_stream(Dictionary::new(), &map));
    let descendant = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => name(GLYPHLESS_FONT_NAME),
        "CIDSystemInfo" => dictionary! {
            "Registry" => literal("Adobe"),
            "Ordering" => literal("Identity"),
            "Supplement" => 0,
        },
        "FontDescriptor" => descriptor,
        "DW" => advance,
        "CIDToGIDMap" => cid_to_gid,
    });
    let to_unicode = doc.add_object(flate_stream(
        Dictionary::new(),
        &to_unicode_cmap(cids.used()),
    ));
    doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => name(GLYPHLESS_FONT_NAME),
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![descendant.into()],
        "ToUnicode" => to_unicode,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn glyphless_font_matches_the_original_bytes() {
        let program = glyphless_truetype();
        assert_eq!(program.len(), 252);
        assert_eq!(
            hex::encode(Sha256::digest(&program)),
            "fc5a96118dbf56006eb9158a6323048342bf29512021cd84d55b62ebcbceceda"
        );
        let mut padded = program.clone();
        padded.resize(program.len().div_ceil(4) * 4, 0);
        let total = padded.chunks(4).fold(0u32, |sum, word| {
            sum.wrapping_add(u32::from_be_bytes(word.try_into().unwrap()))
        });
        assert_eq!(total, 0xB1B0_AFBA);
    }

    #[test]
    fn cids_are_code_points_and_supplementary_characters_avoid_real_ones() {
        let mut map = CidMap::default();
        assert_eq!(map.cid('A'), 0x41);
        assert_eq!(map.cid('ש'), 0x5E9);
        assert_eq!(map.cid('\u{FFFD}'), 0xFFFD);
        assert_eq!(map.cid('𠀋'), 0xD800);
        assert_eq!(map.cid('📄'), 0xD801);
        assert_eq!(map.cid('𠀋'), 0xD800, "stable per character");
        assert_eq!(map.cid('\0'), 0x20);
        let text = String::from_utf8(to_unicode_cmap(map.used())).unwrap();
        assert!(text.contains("<D800> <D840DC0B>"), "{text}");
        assert!(text.contains("<D801> <D83DDCC4>"));
        assert!(text.contains("<0041> <0041>"));
    }

    #[test]
    fn to_unicode_uses_ranges_within_one_high_byte() {
        let mut map = CidMap::default();
        for c in "abcdefg xyz".chars() {
            map.cid(c);
        }
        for code in 0x4DFE..=0x4E02u32 {
            map.cid(char::from_u32(code).unwrap());
        }
        let text = String::from_utf8(to_unicode_cmap(map.used())).unwrap();
        assert!(text.contains("<0061> <0067> <0061>"));
        assert!(text.contains("<0078> <007A> <0078>"));
        assert!(
            text.contains("<4DFE> <4DFF> <4DFE>"),
            "ranges split at the 256 boundary: {text}"
        );
        assert!(text.contains("<4E00> <4E02> <4E00>"));
        assert!(text.contains("1 beginbfchar\n<0020> <0020>"));
        let many: BTreeMap<u16, char> = (0..300u16)
            .map(|i| {
                (
                    0x4E00 + i * 2,
                    char::from_u32(0x4E00 + u32::from(i) * 2).unwrap(),
                )
            })
            .collect();
        let text = String::from_utf8(to_unicode_cmap(&many)).unwrap();
        assert_eq!(
            text.matches("beginbfchar").count(),
            3,
            "at most 100 entries per section"
        );
    }

    #[test]
    fn descent_matches_the_line_split() {
        assert!((descent_units() + 176.4706).abs() < 1e-3);
    }
}
