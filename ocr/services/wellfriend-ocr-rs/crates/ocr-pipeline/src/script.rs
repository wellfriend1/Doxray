//! Script facts the aligner needs, from the Unicode ranges of transcribed
//! text (never from pixels; architecture §8.5): which scripts are written
//! without spaces, which run right to left, and a rough relative advance
//! width per character for the width-fitting dynamic programs.

/// ISO 15924 code for one character, for the scripts the pipeline treats
/// differently; everything else is `Zyyy` (common) or `Latn`.
pub fn script_of(c: char) -> &'static str {
    let u = c as u32;
    match u {
        0x0041..=0x005A | 0x0061..=0x007A | 0x00C0..=0x024F | 0x1E00..=0x1EFF => "Latn",
        0x0370..=0x03FF | 0x1F00..=0x1FFF => "Grek",
        0x0400..=0x052F => "Cyrl",
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => "Hebr",
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
            "Arab"
        }
        0x0700..=0x074F => "Syrc",
        0x0780..=0x07BF => "Thaa",
        0x0900..=0x097F => "Deva",
        0x0980..=0x09FF => "Beng",
        0x0A00..=0x0A7F => "Guru",
        0x0A80..=0x0AFF => "Gujr",
        0x0B00..=0x0B7F => "Orya",
        0x0B80..=0x0BFF => "Taml",
        0x0C00..=0x0C7F => "Telu",
        0x0C80..=0x0CFF => "Knda",
        0x0D00..=0x0D7F => "Mlym",
        0x0D80..=0x0DFF => "Sinh",
        0x0E00..=0x0E7F => "Thai",
        0x0E80..=0x0EFF => "Laoo",
        0x1000..=0x109F => "Mymr",
        0x10A0..=0x10FF => "Geor",
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => "Hang",
        0x1200..=0x139F => "Ethi",
        0x1780..=0x17FF | 0x19E0..=0x19FF => "Khmr",
        0x3040..=0x309F => "Hira",
        0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => "Kana",
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F => "Hani",
        _ => "Zyyy",
    }
}

/// Scripts written without spaces between words (architecture §8.4 step 2).
pub fn is_unspaced(script: &str) -> bool {
    matches!(
        script,
        "Hani" | "Hira" | "Kana" | "Thai" | "Laoo" | "Khmr" | "Mymr"
    )
}

/// Right-to-left scripts.
pub fn is_rtl(script: &str) -> bool {
    matches!(script, "Arab" | "Hebr" | "Syrc" | "Thaa")
}

/// The dominant script of `text` (most letters), `None` without letters.
pub fn dominant_script(text: &str) -> Option<&'static str> {
    let mut counts: Vec<(&'static str, usize)> = Vec::new();
    for c in text.chars() {
        let s = script_of(c);
        if s == "Zyyy" {
            continue;
        }
        match counts.iter_mut().find(|(k, _)| *k == s) {
            Some((_, n)) => *n += 1,
            None => counts.push((s, 1)),
        }
    }
    // Ties keep first appearance, so the result is deterministic.
    let mut best: Option<(&'static str, usize)> = None;
    for (s, n) in counts {
        if best.is_none_or(|(_, b)| n > b) {
            best = Some((s, n));
        }
    }
    best.map(|(s, _)| s)
}

/// Scripts in `text`, ordered by share (ties by first appearance).
pub fn scripts_by_share(text: &str) -> Vec<String> {
    let mut counts: Vec<(&'static str, usize)> = Vec::new();
    for c in text.chars() {
        let s = script_of(c);
        if s == "Zyyy" {
            continue;
        }
        match counts.iter_mut().find(|(k, _)| *k == s) {
            Some((_, n)) => *n += 1,
            None => counts.push((s, 1)),
        }
    }
    let mut indexed: Vec<(usize, &'static str, usize)> = counts
        .into_iter()
        .enumerate()
        .map(|(i, (s, n))| (i, s, n))
        .collect();
    indexed.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
    indexed.into_iter().map(|(_, s, _)| s.to_owned()).collect()
}

/// Brahmic scripts of India and Sri Lanka (Devanagari to Sinhala): letters
/// wider than Latin lowercase, vowel signs and viramas written around them.
pub fn is_indic(script: &str) -> bool {
    matches!(
        script,
        "Deva" | "Beng" | "Guru" | "Gujr" | "Orya" | "Taml" | "Telu" | "Knda" | "Mlym" | "Sinh"
    )
}

/// Relative advance of one character in em units: full-width for CJK and
/// Hangul, narrow for punctuation and `i`/`l`-like letters, average else.
/// Combining marks written above or below a letter (a virama, a nukta, the
/// Devanagari vowel signs ु ृ े, an anusvara, Latin accents) take no width,
/// and spacing vowel signs (ा ी ो) about a third: counted as letters, a
/// Hindi word like स्वीकृत looks twice as wide as its ink. Only ratios
/// matter (the aligner normalizes per line).
pub fn advance(c: char) -> f64 {
    use unicode_general_category::{GeneralCategory, get_general_category};
    match get_general_category(c) {
        GeneralCategory::NonspacingMark | GeneralCategory::EnclosingMark => return 0.0,
        GeneralCategory::SpacingMark => return 0.3,
        _ => {}
    }
    match script_of(c) {
        "Hani" | "Hira" | "Kana" | "Hang" => 1.0,
        // The danda and double danda are bars, like `|`.
        s if is_indic(s) => {
            if matches!(c, '\u{0964}' | '\u{0965}') {
                0.3
            } else {
                0.62
            }
        }
        _ => match c {
            ' ' => 0.28,
            '.' | ',' | ':' | ';' | '\'' | '!' | '|' | 'i' | 'l' | 'j' | 'I' | '(' | ')' | '['
            | ']' => 0.3,
            'f' | 't' | 'r' | '-' | '/' => 0.38,
            'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.85,
            c if c.is_uppercase() => 0.66,
            c if c.is_ascii_digit() => 0.56,
            _ => 0.52,
        },
    }
}

/// Expected advance of a word in em units.
pub fn text_advance(text: &str) -> f64 {
    text.chars().map(advance).sum::<f64>().max(0.1)
}

/// Scripts written without spaces whose words come from a dictionary
/// (plan §6.8): Thai, Lao, Khmer and Myanmar.
pub fn needs_dictionary_words(script: &str) -> bool {
    matches!(script, "Thai" | "Laoo" | "Khmr" | "Mymr")
}

/// Dictionary word boundaries of `text` (byte offsets, `0` and
/// `text.len()` included), from ICU4X's compiled dictionaries for Thai,
/// Lao, Khmer and Myanmar; other text breaks by the Unicode word rules.
pub fn dictionary_breaks(text: &str) -> Vec<usize> {
    use icu_segmenter::WordSegmenter;
    use icu_segmenter::options::WordBreakInvariantOptions;
    use std::sync::OnceLock;
    static SEGMENTER: OnceLock<icu_segmenter::WordSegmenterBorrowed<'static>> = OnceLock::new();
    let s = SEGMENTER
        .get_or_init(|| WordSegmenter::new_dictionary(WordBreakInvariantOptions::default()));
    let mut out: Vec<usize> = s.segment_str(text).collect();
    if out.first() != Some(&0) {
        out.insert(0, 0);
    }
    if out.last() != Some(&text.len()) {
        out.push(text.len());
    }
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_words_for_thai_lao_khmer_and_myanmar() {
        let words = |t: &str| -> Vec<String> {
            dictionary_breaks(t)
                .windows(2)
                .map(|w| t[w[0]..w[1]].to_owned())
                .collect()
        };
        assert_eq!(words("ทุกสองสัปดาห์"), ["ทุก", "สอง", "สัปดาห์"]);
        for sample in ["ສະບາຍດີປະເທດລາວ", "ប្រទេសកម្ពុជាស្អាត", "မြန်မာနိုင်ငံသည်လှပသည်"]
        {
            let w = words(sample);
            assert!(w.len() >= 2, "{sample}: {w:?}");
            assert_eq!(w.concat(), sample);
        }
        assert!(needs_dictionary_words("Thai") && needs_dictionary_words("Mymr"));
        assert!(!needs_dictionary_words("Hani") && !needs_dictionary_words("Latn"));
    }

    #[test]
    fn indic_vowel_signs_and_viramas_take_little_or_no_advance() {
        // स्वीकृत: स ् व ी क ृ त, seven code points, four letters wide.
        let w = text_advance("स्वीकृत");
        assert!((w - (4.0 * 0.62 + 0.3)).abs() < 1e-9, "{w}");
        assert_eq!(advance('\u{094D}'), 0.0); // virama
        assert_eq!(advance('\u{0947}'), 0.0); // vowel sign e, above
        assert_eq!(advance('\u{0902}'), 0.0); // anusvara
        assert_eq!(advance('\u{093E}'), 0.3); // vowel sign aa, spacing
        assert_eq!(advance('।'), 0.3);
        // Bengali and Gurmukhi the same way.
        assert_eq!(advance('\u{09CD}'), 0.0);
        assert_eq!(advance('\u{0A4D}'), 0.0);
        assert!((text_advance("ਪੰਜਾਬੀ") - (3.0 * 0.62 + 2.0 * 0.3)).abs() < 1e-9);
        // Latin unchanged; a combining accent takes nothing.
        assert_eq!(advance('a'), 0.52);
        assert_eq!(advance('\u{0301}'), 0.0);
        assert!(is_indic("Deva") && is_indic("Beng") && is_indic("Guru") && !is_indic("Thai"));
    }

    #[test]
    fn scripts_directions_and_spacing() {
        assert_eq!(dominant_script("Hello world"), Some("Latn"));
        assert_eq!(dominant_script("مرحبا بالعالم"), Some("Arab"));
        assert_eq!(dominant_script("東京都庁"), Some("Hani"));
        assert_eq!(dominant_script("12 34"), None);
        assert!(is_rtl("Hebr") && !is_rtl("Latn"));
        assert!(is_unspaced("Thai") && is_unspaced("Kana") && !is_unspaced("Hang"));
        assert_eq!(
            scripts_by_share("नमस्ते hello world"),
            vec!["Latn".to_string(), "Deva".to_string()]
        );
        assert!(text_advance("WWW") > text_advance("iii"));
    }
}
