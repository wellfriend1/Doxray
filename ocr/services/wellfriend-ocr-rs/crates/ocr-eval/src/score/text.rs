//! Text normalization and edit distance for CER and WER.

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

/// NFC, whitespace runs (including line breaks) collapsed to one space and
/// trimmed, and optionally case-folded (Unicode lowercase, then NFC again).
pub fn normalize(text: &str, case_fold: bool) -> String {
    let nfc: String = text.nfc().collect();
    let collapsed = nfc.split_whitespace().collect::<Vec<_>>().join(" ");
    if case_fold {
        collapsed.to_lowercase().nfc().collect()
    } else {
        collapsed
    }
}

/// Levenshtein distance (unit insert, delete and substitute costs) between
/// two sequences.
pub fn levenshtein<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[prefix..], &b[prefix..]);
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a, b) = (&a[..a.len() - suffix], &b[..b.len() - suffix]);
    if a.is_empty() || b.is_empty() {
        return a.len().max(b.len());
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, x) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let substitute = prev[j] + usize::from(x != y);
            cur[j + 1] = substitute.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Levenshtein distance divided by the longer length (0 when both are empty).
pub fn normalized_distance<T: PartialEq>(a: &[T], b: &[T]) -> f64 {
    let longest = a.len().max(b.len());
    if longest == 0 {
        0.0
    } else {
        levenshtein(a, b) as f64 / longest as f64
    }
}

/// Edits needed to turn the hypothesis into the reference, and both lengths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditCounts {
    pub edits: u64,
    pub reference: u64,
    pub hypothesis: u64,
}

impl EditCounts {
    pub fn add(&mut self, other: &EditCounts) {
        self.edits += other.edits;
        self.reference += other.reference;
        self.hypothesis += other.hypothesis;
    }

    /// Edits per reference unit. With an empty reference: 0 when the
    /// hypothesis is empty too, otherwise 1.
    pub fn rate(&self) -> f64 {
        if self.reference == 0 {
            if self.edits == 0 { 0.0 } else { 1.0 }
        } else {
            self.edits as f64 / self.reference as f64
        }
    }
}

/// Character edits between two normalized texts (Unicode scalar values).
pub fn char_edits(reference: &str, hypothesis: &str) -> EditCounts {
    let r: Vec<char> = reference.chars().collect();
    let h: Vec<char> = hypothesis.chars().collect();
    EditCounts {
        edits: levenshtein(&r, &h) as u64,
        reference: r.len() as u64,
        hypothesis: h.len() as u64,
    }
}

/// Word edits between two normalized texts (whitespace-separated tokens).
pub fn word_edits(reference: &str, hypothesis: &str) -> EditCounts {
    let r: Vec<&str> = reference.split_whitespace().collect();
    let h: Vec<&str> = hypothesis.split_whitespace().collect();
    EditCounts {
        edits: levenshtein(&r, &h) as u64,
        reference: r.len() as u64,
        hypothesis: h.len() as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levenshtein_matches_known_distances() {
        let d = |a: &str, b: &str| {
            levenshtein(
                &a.chars().collect::<Vec<_>>(),
                &b.chars().collect::<Vec<_>>(),
            )
        };
        assert_eq!(d("kitten", "sitting"), 3);
        assert_eq!(d("", "abc"), 3);
        assert_eq!(d("abc", ""), 3);
        assert_eq!(d("flaw", "lawn"), 2);
        assert_eq!(d("same", "same"), 0);
        assert_eq!(d("abcdef", "azcdxf"), 2);
    }

    #[test]
    fn normalization_is_nfc_with_collapsed_whitespace_and_optional_case_folding() {
        // "e" + combining acute vs precomposed "é".
        assert_eq!(
            normalize("Cafe\u{301}  au\n\tlait ", false),
            "Caf\u{e9} au lait"
        );
        assert_eq!(normalize("ÉTÉ  Été", true), "été été");
        assert_eq!(normalize("ÉTÉ", false), "ÉTÉ");
    }

    #[test]
    fn cer_and_wer_count_edits_against_the_reference() {
        let c = char_edits("hello world", "hallo world");
        assert_eq!((c.edits, c.reference), (1, 11));
        let w = word_edits("the quick brown fox", "the quick fox");
        assert_eq!((w.edits, w.reference, w.hypothesis), (1, 4, 3));
        assert_eq!(EditCounts::default().rate(), 0.0);
        assert_eq!(char_edits("", "x").rate(), 1.0);
    }
}
