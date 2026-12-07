//! Names people see (organisation names, display names) that cannot
//! impersonate (QF-4473): NFKC-normalised, free of invisible and
//! text-direction control characters, and not a lookalike (Unicode UTS #39
//! confusable skeleton) of a reserved name or, for organisations, of another
//! organisation's name.
//!
//! Each refusal has its own registered error code ([`NameRefusal::code`]).

use unicode_normalization::UnicodeNormalization;
use unicode_security::confusable_detection::skeleton;

/// Names nobody may take, nor anything that looks like them.
pub const RESERVED_NAMES: [&str; 6] = [
    "Wellfriend",
    "Admin",
    "Support",
    "Security",
    "Billing",
    "Official",
];

/// The brand: refused as any word of a name too ("Wellfriend Team").
const BRAND: &str = "Wellfriend";

/// Why a name is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameRefusal {
    /// Bidirectional overrides and isolates, zero-width and other format
    /// characters (they change how a name reads without being seen).
    FormatCharacters,
    /// The name is, or looks like, a reserved name.
    Reserved,
    /// The name looks like another organisation's name.
    Confusable,
}

impl NameRefusal {
    /// The registered error code (`shared/error-codes.json`).
    pub fn code(self) -> &'static str {
        match self {
            Self::FormatCharacters => "NAME_FORMAT_CHARACTERS",
            Self::Reserved => "NAME_RESERVED",
            Self::Confusable => "NAME_CONFUSABLE",
        }
    }
}

/// Invisible format characters (general category Cf), bidi controls, and the
/// blank fillers that render as nothing.
pub fn is_format_character(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x0600..=0x0605
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x115F
            | 0x1160
            | 0x17B4
            | 0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
    )
}

/// NFKC normalisation (`ｗｅｌｌ` → `well`, `ﬁ` → `fi`).
pub fn normalize(value: &str) -> String {
    value.nfkc().collect()
}

/// Whether the text carries an invisible or text-direction control character.
pub fn has_format_characters(value: &str) -> bool {
    value.chars().any(is_format_character)
}

fn compact(value: impl Iterator<Item = char>) -> String {
    value
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_' | '.' | '\'' | '\u{2019}'))
        .collect()
}

/// The comparison keys of a name: the UTS #39 skeleton of its lower-case and
/// of its upper-case form (`I`/`l` and `rn`/`m` collapse in one or the other),
/// without spaces and joining punctuation. Two names whose keys meet look
/// alike.
pub fn skeleton_keys(value: &str) -> [String; 2] {
    let normalized = normalize(value);
    let lower = compact(skeleton(&normalized.to_lowercase()));
    let upper = compact(skeleton(&normalized.to_uppercase())).to_lowercase();
    [lower, upper]
}

/// Whether two names look alike.
pub fn confusable(left: &str, right: &str) -> bool {
    let [a1, a2] = skeleton_keys(left);
    let [b1, b2] = skeleton_keys(right);
    (!a1.is_empty() && a1 == b1) || (!a2.is_empty() && a2 == b2)
}

/// Whether the name is, or looks like, a reserved name, or uses the brand as
/// one of its words.
pub fn is_reserved(value: &str) -> bool {
    RESERVED_NAMES
        .iter()
        .any(|reserved| confusable(value, reserved))
        || normalize(value)
            .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '.' | ',' | '&' | '/'))
            .any(|word| !word.is_empty() && confusable(word, BRAND))
}

/// The checks every displayed name passes: the NFKC form, refused when it
/// carries a format character or is a reserved name.
pub fn check(value: &str) -> Result<String, NameRefusal> {
    let normalized = normalize(value);
    if has_format_characters(value) || has_format_characters(&normalized) {
        return Err(NameRefusal::FormatCharacters);
    }
    if is_reserved(&normalized) {
        return Err(NameRefusal::Reserved);
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfkc_is_applied() {
        assert_eq!(check("Ａｃｍｅ Ltd").unwrap(), "Acme Ltd");
        assert_eq!(check("ﬁne foods").unwrap(), "fine foods");
    }

    #[test]
    fn bidi_and_invisible_characters_are_refused() {
        for bad in [
            "Acme\u{202E}dtL",
            "Acme\u{2066}Ltd\u{2069}",
            "Ac\u{200B}me",
            "Ac\u{200D}me",
            "\u{FEFF}Acme",
            "Acme\u{00AD}",
            "Acme\u{E0041}",
            "Acme\u{3164}",
        ] {
            assert_eq!(check(bad), Err(NameRefusal::FormatCharacters), "{bad:?}");
        }
    }

    #[test]
    fn reserved_names_and_their_lookalikes_are_refused() {
        for bad in [
            "Wellfriend",
            "wellfriend",
            "WELLFRIEND",
            "Well friend",
            "WeIlfriend",
            "We11friend",
            "W\u{0435}llfriend",
            "Ｗｅｌｌｆｒｉｅｎｄ",
            "Wellfriend Team",
            "Admin",
            "ADMlN",
            "\u{0410}dmin",
            "Support",
            "Supp\u{043E}rt",
            "Security",
            "Billing",
            "Bi11ing",
            "Official",
        ] {
            assert_eq!(check(bad), Err(NameRefusal::Reserved), "{bad:?}");
        }
        for fine in ["Acme Ltd", "Badminton Club", "Acme Support Desk", "Security Systems Ltd", "Ada Lovelace"] {
            assert!(check(fine).is_ok(), "{fine}");
        }
    }

    #[test]
    fn organisation_lookalikes_meet() {
        assert!(confusable("Acme Ltd", "ACME LTD"));
        assert!(confusable("Acme Ltd", "\u{0410}cme Ltd"));
        assert!(confusable("Paypal", "PayPaI"));
        assert!(confusable("Modern", "Rnodern"));
        assert!(!confusable("Acme Ltd", "Acne Ltd"));
        assert_eq!(NameRefusal::Confusable.code(), "NAME_CONFUSABLE");
    }
}
