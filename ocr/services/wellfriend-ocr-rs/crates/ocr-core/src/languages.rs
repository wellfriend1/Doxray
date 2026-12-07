//! Language tiers (architecture §8.5 "Launch tiers"): Tier 1 languages are
//! golden-set tested to the full §17 targets; every other language the model
//! reads is Tier 2 (best effort), and the result says so per page
//! (`Page.language_tier`).
//!
//! Tiers are decided from the BCP-47 tags the read reported (never guessed
//! by code): a page is Tier 1 when every tag it reports is a Tier 1
//! language, Tier 2 when any is not, and has no tier when it reports none
//! (blank pages, text-layer and spreadsheet pages, which no model read).

/// The Tier 1 languages of architecture §8.5 as BCP-47 primary language
/// subtags (lowercase). Chinese covers Simplified and Traditional; Punjabi
/// is Tier 1 in Gurmukhi only (see [`is_tier1`]); Hebrew also matches its
/// legacy tag `iw`, Filipino the Tagalog tag `tl`, Indonesian the legacy
/// `in`, and Malay the individual-language tag `zsm`.
pub const TIER1_LANGUAGES: [&str; 35] = [
    "en",  // English
    "hi",  // Hindi
    "es",  // Spanish
    "zh",  // Chinese (Simplified and Traditional)
    "ar",  // Arabic
    "fr",  // French
    "bn",  // Bengali
    "pt",  // Portuguese
    "ru",  // Russian
    "ur",  // Urdu
    "id",  // Indonesian
    "de",  // German
    "ja",  // Japanese
    "mr",  // Marathi
    "te",  // Telugu
    "tr",  // Turkish
    "ta",  // Tamil
    "vi",  // Vietnamese
    "ko",  // Korean
    "it",  // Italian
    "gu",  // Gujarati
    "kn",  // Kannada
    "ml",  // Malayalam
    "pa",  // Punjabi (Gurmukhi)
    "or",  // Odia
    "fa",  // Persian
    "th",  // Thai
    "pl",  // Polish
    "uk",  // Ukrainian
    "nl",  // Dutch
    "he",  // Hebrew
    "el",  // Greek
    "ms",  // Malay
    "fil", // Filipino
    "sw",  // Swahili
];

/// Older or alternative primary subtags of Tier 1 languages.
const ALIASES: [(&str, &str); 5] = [
    ("iw", "he"),
    ("in", "id"),
    ("tl", "fil"),
    ("zsm", "ms"),
    ("swh", "sw"),
];

/// Whether one BCP-47 tag names a Tier 1 language. Case and `_` separators
/// are tolerated; Punjabi written in Shahmukhi (`pa-Arab`, `pa-PK`) is Tier 2.
pub fn is_tier1(tag: &str) -> bool {
    let tag = tag.trim().replace('_', "-").to_ascii_lowercase();
    let mut parts = tag.split('-');
    let primary = parts.next().unwrap_or("");
    let primary = ALIASES
        .iter()
        .find(|(alias, _)| *alias == primary)
        .map_or(primary, |(_, to)| to);
    if !TIER1_LANGUAGES.contains(&primary) {
        return false;
    }
    if primary == "pa" {
        return !parts.any(|p| p == "arab" || p == "pk");
    }
    true
}

/// A page's language tier from the tags its read reported: `Some(1)` when
/// every tag is Tier 1, `Some(2)` when any is not, `None` without tags.
pub fn language_tier(tags: &[String]) -> Option<u8> {
    let tags: Vec<&str> = tags
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .collect();
    if tags.is_empty() {
        return None;
    }
    Some(if tags.iter().all(|t| is_tier1(t)) {
        1
    } else {
        2
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(list: &[&str]) -> Vec<String> {
        list.iter().map(|t| (*t).to_owned()).collect()
    }

    #[test]
    fn tier_one_is_the_architecture_list_and_everything_else_is_tier_two() {
        // Every language named in architecture §8.5 Tier 1, as a tag.
        for tag in [
            "en", "en-GB", "hi", "es-MX", "zh-Hans", "zh-Hant", "zh-TW", "ar", "fr", "bn", "pt-BR",
            "ru", "ur", "id", "de", "ja", "mr", "te", "tr", "ta", "vi", "ko", "it", "gu", "kn",
            "ml", "pa", "pa-Guru", "or", "fa", "th", "pl", "uk", "nl", "he", "iw", "el", "ms",
            "fil", "tl", "sw", "EN_us",
        ] {
            assert!(is_tier1(tag), "{tag}");
        }
        // Tier 2 examples from §8.5, Shahmukhi Punjabi, and nonsense.
        for tag in [
            "ne", "si", "km", "my", "am", "ka", "hy", "mn", "sv", "nb", "da", "fi", "is", "lt",
            "lv", "et", "sr", "hr", "bs", "sq", "pa-Arab", "pa-PK", "xx", "",
        ] {
            assert!(!is_tier1(tag), "{tag}");
        }
        assert_eq!(TIER1_LANGUAGES.len(), 35);
    }

    #[test]
    fn a_page_is_tier_two_when_any_language_is_and_has_no_tier_without_tags() {
        assert_eq!(language_tier(&tags(&["en", "hi"])), Some(1));
        assert_eq!(language_tier(&tags(&["en", "ne"])), Some(2));
        assert_eq!(language_tier(&tags(&["si"])), Some(2));
        assert_eq!(language_tier(&[]), None);
        assert_eq!(language_tier(&tags(&[" "])), None);
    }
}
