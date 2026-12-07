//! `StandardFontEmbedder` for the two standard fonts the Wellfriend documents
//! use: WinAnsi encoding, `widthOfTextAtSize` (advance widths plus pair
//! kerning) and the font dictionary.

use super::object::{Dict, Obj};
use super::standard_fonts::{WIN_ANSI_IDENTITY, WIN_ANSI_MAPPED, helvetica, helvetica_bold};

/// `StandardFonts.Helvetica` / `StandardFonts.HelveticaBold`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandardFont {
    Helvetica,
    HelveticaBold,
}

impl StandardFont {
    /// The AFM `FontName` (the `BaseFont` and the resource-name tag).
    pub fn name(self) -> &'static str {
        match self {
            Self::Helvetica => "Helvetica",
            Self::HelveticaBold => "Helvetica-Bold",
        }
    }

    fn metrics(self) -> (&'static [u16; 224], &'static [(u8, u8, i16)]) {
        match self {
            Self::Helvetica => (&helvetica::WIDTHS, helvetica::KERNING),
            Self::HelveticaBold => (&helvetica_bold::WIDTHS, helvetica_bold::KERNING),
        }
    }

    /// `encodeTextAsGlyphs(text)`: the WinAnsi code of every code point, or
    /// pdf-lib's refusal for one WinAnsi cannot encode.
    pub fn encode(self, text: &str) -> Result<Vec<u8>, String> {
        text.chars()
            .map(|c| {
                win_ansi_code(c as u32)
                    .ok_or_else(|| format!("WinAnsi cannot encode \"{c}\" (0x{:04x})", c as u32))
            })
            .collect()
    }

    /// `font.widthOfTextAtSize(text, size)`.
    pub fn width_of_text_at_size(self, text: &str, size: f64) -> Result<f64, String> {
        Ok(self.width_of_codes(&self.encode(text)?, size))
    }

    /// `widthOfTextAtSize` over already-encoded codes.
    pub fn width_of_codes(self, codes: &[u8], size: f64) -> f64 {
        let (widths, kerning) = self.metrics();
        let mut total = 0.0_f64;
        for (index, left) in codes.iter().enumerate() {
            let kern = codes
                .get(index + 1)
                .and_then(|right| {
                    kerning
                        .binary_search_by(|(l, r, _)| (*l, *r).cmp(&(*left, *right)))
                        .ok()
                })
                .map_or(0, |at| kerning[at].2);
            let width = widths[usize::from(*left) - 32];
            total += f64::from(if width == 0 { 250 } else { width }) + f64::from(kern);
        }
        total * (size / 1000.0)
    }

    /// `embedIntoContext`: the Type1 font dictionary.
    pub(crate) fn dict(self) -> Dict {
        Dict::new()
            .with("Type", Obj::name("Font"))
            .with("Subtype", Obj::name("Type1"))
            .with("BaseFont", Obj::name(self.name()))
            .with("Encoding", Obj::name("WinAnsiEncoding"))
    }
}

/// `Encodings.WinAnsi.encodeUnicodeCodePoint(codePoint).code`.
fn win_ansi_code(code_point: u32) -> Option<u8> {
    if WIN_ANSI_IDENTITY.binary_search(&code_point).is_ok() {
        return Some(code_point as u8);
    }
    WIN_ANSI_MAPPED
        .binary_search_by(|(unicode, _)| unicode.cmp(&code_point))
        .ok()
        .map(|at| WIN_ANSI_MAPPED[at].1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values of pdf-lib's `widthOfTextAtSize` for the same text.
    #[test]
    fn widths_match_pdf_lib() {
        let regular = StandardFont::Helvetica;
        let bold = StandardFont::HelveticaBold;
        assert_eq!(regular.width_of_text_at_size("AV", 1000.0).unwrap(), 1264.0);
        assert_eq!(regular.width_of_text_at_size("abc", 10.0).unwrap(), 16.12);
        assert_eq!(
            bold.width_of_text_at_size("Wellfriend", 20.0).unwrap(),
            95.98
        );
        assert_eq!(regular.encode("\u{20ac}\u{e9}").unwrap(), vec![128, 233]);
        assert!(regular.encode("\u{2603}").is_err());
    }
}
