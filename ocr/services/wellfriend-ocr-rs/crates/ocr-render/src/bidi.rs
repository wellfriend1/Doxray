//! Logical-to-visual reordering for the searchable PDF's
//! [`crate::RtlGlyphOrder::Visual`] mode.
//!
//! Moved from `wellfriend-execution-rs/tools-worker/src/ai/text_layer.rs`
//! (`visual_order`, `is_rtl`, `is_number`, `layer_text`), itself a port of
//! the Python worker's `_visual_order`; the expected values in the tests
//! below are the original ones.

use unicode_bidi::BidiClass;

/// Tabs and other control characters become spaces. (A Rust string cannot
/// hold the lone surrogates the original replaced with U+FFFD.)
pub fn layer_text(text: &str) -> String {
    text.chars()
        .map(|c| {
            let code = u32::from(c);
            if code < 0x20 || (0x7F..0xA0).contains(&code) {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn is_rtl(class: BidiClass) -> bool {
    matches!(class, BidiClass::R | BidiClass::AL)
}

fn is_number(class: BidiClass) -> bool {
    matches!(class, BidiClass::EN | BidiClass::AN)
}

/// Logical (reading) order to the visual order a PDF draws glyphs in.
///
/// Extractors and viewers read right-to-left runs back from visual order, so
/// Arabic or Hebrew written in logical order would extract reversed. This is
/// a compact form of the Unicode bidi algorithm: the paragraph level comes
/// from the first strong character, numbers inside right-to-left text stay
/// left-to-right, neutrals take the direction shared by both neighbours,
/// marks follow their base, and runs are reversed from the highest level down
/// (rule L2). Lines without RTL text are unchanged.
pub fn visual_order(line: &str) -> String {
    let classes: Vec<BidiClass> = line.chars().map(unicode_bidi::bidi_class).collect();
    if !classes.iter().any(|class| is_rtl(*class)) {
        return line.to_owned();
    }
    let base = classes
        .iter()
        .find_map(|class| match class {
            BidiClass::L => Some(0u8),
            class if is_rtl(*class) => Some(1),
            _ => None,
        })
        .unwrap_or(0);
    // A number reads with the surrounding RTL text.
    let strong: Vec<Option<u8>> = classes
        .iter()
        .map(|class| match class {
            BidiClass::L => Some(0),
            class if is_rtl(*class) || is_number(*class) => Some(1),
            _ => None,
        })
        .collect();
    // Nearest strong direction before each index (numbers included, and
    // numbers excluded) and after it (numbers included).
    let count = classes.len();
    let mut before_any = vec![base; count];
    let mut before_letter = vec![base; count];
    let (mut any, mut letter) = (base, base);
    for index in 0..count {
        before_any[index] = any;
        before_letter[index] = letter;
        if let Some(direction) = strong[index] {
            any = direction;
            if !is_number(classes[index]) {
                letter = direction;
            }
        }
    }
    let mut after_any = vec![base; count];
    let mut next = base;
    for index in (0..count).rev() {
        after_any[index] = next;
        if let Some(direction) = strong[index] {
            next = direction;
        }
    }
    let mut levels: Vec<u8> = Vec::with_capacity(count);
    for (index, class) in classes.iter().enumerate() {
        if *class == BidiClass::NSM
            && let Some(previous) = levels.last()
        {
            levels.push(*previous);
            continue;
        }
        if is_number(*class) {
            levels.push(if before_letter[index] == 1 || base == 1 {
                2
            } else {
                0
            });
            continue;
        }
        let direction = strong[index].unwrap_or_else(|| {
            if before_any[index] == after_any[index] {
                before_any[index]
            } else {
                base
            }
        });
        levels.push(if direction == 1 {
            1
        } else if base == 1 {
            2
        } else {
            0
        });
    }
    let mut chars: Vec<char> = line.chars().collect();
    let highest = levels.iter().copied().max().unwrap_or(0);
    for level in (1..=highest).rev() {
        let mut index = 0;
        while index < chars.len() {
            if levels[index] >= level {
                let mut end = index;
                while end < chars.len() && levels[end] >= level {
                    end += 1;
                }
                chars[index..end].reverse();
                levels[index..end].reverse();
                index = end;
            } else {
                index += 1;
            }
        }
    }
    chars.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visual_order_matches_the_original() {
        // Expected values were produced by the Python `_visual_order`.
        let cases = [
            ("Hello world", "Hello world"),
            ("שלום עולם", "םלוע םולש"),
            ("مرحبا بالعالم 123 و 45", "45 و 123 ملاعلاب ابحرم"),
            ("Total שלום", "Total םולש"),
            ("שלום 2026", "2026 םולש"),
            ("Invoice 12345", "Invoice 12345"),
            ("ABC שלום, עולם! DEF", "ABC םלוע ,םולש! DEF"),
            ("(שלום) [abc] 12.5% עולם", "םלוע %5.12 ]abc[ )םולש("),
            ("عدد ٣٤٥ و 12", "12 و ٣٤٥ ددع"),
            ("a\u{5d0}\u{5b0}\u{5d1} b", "a\u{5d1}\u{5b0}\u{5d0} b"),
            ("\u{5d0} - 1,234.50 $ x", "x $ 50.234,1 - \u{5d0}"),
            (" ", " "),
            ("", ""),
            ("123 456", "123 456"),
            (
                "\u{627}\u{64e}\u{644} abc 12 def \u{5d0}",
                "\u{5d0} def 12 abc \u{644}\u{64e}\u{627}",
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(visual_order(input), expected, "{input}");
        }
        assert_eq!(
            visual_order("مرحبا بالعالم"),
            "مرحبا بالعالم".chars().rev().collect::<String>()
        );
    }

    #[test]
    fn layer_text_matches_the_original() {
        assert_eq!(
            layer_text("a\tb\u{0}c\u{7f}d\u{9f}e\u{a0}f\u{1F4C4}"),
            "a b c d e\u{a0}f\u{1F4C4}"
        );
    }
}
