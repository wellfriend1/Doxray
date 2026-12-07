//! Fixed-point decimals for Extract (architecture §11.1 "Number parsing"):
//! integer minor units plus a scale, never floats, so checks never fail
//! because of rounding. Parses Western (1,234.56), European (1.234,56),
//! Indian (1,23,456.78), Swiss (1'234.56) and space-grouped (1 234,56)
//! numbers, currency signs and codes, and negatives written `-500`,
//! `(500.00)`, `500.00-` or `500.00 CR`.

use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decimal {
    /// The value times 10^scale.
    pub units: i128,
    pub scale: u32,
}

/// How a document writes numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberFormat {
    /// `.` decimal point; `,` (Western and Indian grouping), `'` or space groups.
    DotDecimal,
    /// `,` decimal comma; `.`, space or `'` groups.
    CommaDecimal,
}

/// 10^n, saturating at `i128::MAX` (past 10^38): scaling up then
/// saturates with the right sign, and scaling down by it gives zero.
fn pow10(n: u32) -> i128 {
    10i128.checked_pow(n).unwrap_or(i128::MAX)
}

impl Decimal {
    pub const ZERO: Decimal = Decimal { units: 0, scale: 0 };

    pub fn new(units: i128, scale: u32) -> Decimal {
        Decimal { units, scale }
    }

    fn rescaled(&self, scale: u32) -> i128 {
        if scale >= self.scale {
            self.units.saturating_mul(pow10(scale - self.scale))
        } else {
            self.units / pow10(self.scale - scale)
        }
    }

    pub fn add(&self, o: &Decimal) -> Decimal {
        let s = self.scale.max(o.scale);
        Decimal {
            units: self.rescaled(s).saturating_add(o.rescaled(s)),
            scale: s,
        }
    }

    pub fn sub(&self, o: &Decimal) -> Decimal {
        let s = self.scale.max(o.scale);
        Decimal {
            units: self.rescaled(s).saturating_sub(o.rescaled(s)),
            scale: s,
        }
    }

    pub fn mul(&self, o: &Decimal) -> Decimal {
        Decimal {
            units: self.units.saturating_mul(o.units),
            scale: self.scale.saturating_add(o.scale),
        }
    }

    // Saturating: arithmetic on absurd model values saturates at the i128
    // bounds, and a wrapped `abs` of `i128::MIN` would be negative, which
    // makes every `within` check pass.
    pub fn neg(&self) -> Decimal {
        Decimal {
            units: self.units.saturating_neg(),
            scale: self.scale,
        }
    }

    pub fn abs(&self) -> Decimal {
        Decimal {
            units: self.units.saturating_abs(),
            scale: self.scale,
        }
    }

    pub fn is_zero(&self) -> bool {
        self.units == 0
    }

    /// `|self - o| <= tolerance`.
    pub fn within(&self, o: &Decimal, tolerance: &Decimal) -> bool {
        self.sub(o).abs().cmp_value(tolerance) != Ordering::Greater
    }

    /// `|self - o| <= percent% of |o|` (percent in hundredths: 100 = 1 %).
    pub fn within_percent(&self, o: &Decimal, hundredths_of_percent: i128) -> bool {
        let diff = self.sub(o).abs();
        let s = diff.scale.max(o.scale);
        diff.rescaled(s).saturating_mul(10_000)
            <= o.abs().rescaled(s).saturating_mul(hundredths_of_percent)
    }

    pub fn cmp_value(&self, o: &Decimal) -> Ordering {
        let s = self.scale.max(o.scale);
        self.rescaled(s).cmp(&o.rescaled(s))
    }

    /// One minor unit at this value's scale (at least cents).
    pub fn minor_unit(scale: u32) -> Decimal {
        Decimal { units: 1, scale }
    }

    /// Parses a number in a known format. `None` when it is not a number.
    pub fn parse_with(text: &str, format: NumberFormat) -> Option<Decimal> {
        let mut t = text.trim().to_owned();
        let mut negative = false;
        let upper = t.to_uppercase();
        for suffix in [" CR", "CR"] {
            if upper.ends_with(suffix) && t.len() > suffix.len() {
                t.truncate(t.len() - suffix.len());
                negative = true;
                break;
            }
        }
        if !negative {
            for suffix in [" DR", "DR"] {
                if upper.ends_with(suffix) && t.len() > suffix.len() {
                    t.truncate(t.len() - suffix.len());
                    break;
                }
            }
        }
        let mut t = t.trim().replace('\u{066B}', ".").replace('\u{066C}', ",");
        if t.starts_with('(') && t.ends_with(')') {
            negative = !negative;
            t = t[1..t.len() - 1].to_owned();
        }
        // Currency signs and ISO codes around the number.
        let t: String = t
            .chars()
            .filter(|c| {
                !matches!(
                    c,
                    '$' | '€' | '£' | '¥' | '₹' | '₩' | '₽' | '₺' | '₫' | '₦' | '₱' | '฿'
                )
            })
            .collect();
        let t = t
            .trim()
            .trim_start_matches(|c: char| c.is_ascii_uppercase())
            .trim_end_matches(|c: char| c.is_ascii_uppercase())
            .trim();
        let mut t = t.to_owned();
        if let Some(r) = t.strip_prefix('-').or_else(|| t.strip_prefix('−')) {
            negative = !negative;
            t = r.trim().to_owned();
        } else if let Some(r) = t.strip_prefix('+') {
            t = r.trim().to_owned();
        }
        if let Some(r) = t.strip_suffix('-') {
            negative = !negative;
            t = r.trim().to_owned();
        }
        let (point, groups): (char, &[char]) = match format {
            NumberFormat::DotDecimal => ('.', &[',', '\'', ' ', '\u{202F}', '\u{00A0}']),
            NumberFormat::CommaDecimal => (',', &['.', '\'', ' ', '\u{202F}', '\u{00A0}']),
        };
        let mut int = String::new();
        let mut frac = String::new();
        let mut seen_point = false;
        for c in t.chars() {
            if c == point {
                if seen_point {
                    return None;
                }
                seen_point = true;
            } else if groups.contains(&c) {
                if seen_point {
                    return None;
                }
            } else {
                // Non-ASCII digits (Arabic-Indic, Devanagari, full-width) count too.
                let ch = char::from_digit(digit_value(c)?, 10)?;
                if seen_point {
                    frac.push(ch)
                } else {
                    int.push(ch)
                }
            }
        }
        if int.is_empty() && frac.is_empty() {
            return None;
        }
        let scale = frac.len() as u32;
        if scale > 18 || int.len() > 20 {
            return None;
        }
        let digits = format!("{}{}", if int.is_empty() { "0" } else { &int }, frac);
        let units: i128 = digits.parse().ok()?;
        Some(Decimal {
            units: if negative { -units } else { units },
            scale,
        })
    }

    /// Parses with the format guessed from this value alone; ambiguous
    /// values (`1,234` or `1.234`) read as Western.
    pub fn parse(text: &str) -> Option<Decimal> {
        Decimal::parse_with(text, guess_format(&[text]))
    }
}

/// The value of a decimal digit in any of the common scripts.
pub fn digit_value(c: char) -> Option<u32> {
    if let Some(d) = c.to_digit(10) {
        return Some(d);
    }
    const ZEROS: [u32; 18] = [
        0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6,
        0x0D66, 0x0E50, 0x0ED0, 0x1040, 0x17E0, 0x1810, 0xFF10,
    ];
    let u = c as u32;
    ZEROS
        .iter()
        .find(|&&z| (z..z + 10).contains(&u))
        .map(|z| u - z)
}

/// Guesses a document's number format from its printed numbers: the last
/// separator before 1–2 trailing digits is the decimal point.
pub fn guess_format(values: &[&str]) -> NumberFormat {
    let (mut dot, mut comma) = (0, 0);
    for v in values {
        let t: Vec<char> = v
            .trim()
            .trim_end_matches(|c: char| !c.is_ascii_digit())
            .chars()
            .collect();
        let last_sep = t.iter().rposition(|c| *c == '.' || *c == ',');
        if let Some(p) = last_sep {
            let tail = t.len() - p - 1;
            let has_other = t[..p]
                .iter()
                .any(|c| (*c == '.' || *c == ',') && *c != t[p]);
            if tail == 1 || tail == 2 || has_other {
                if t[p] == '.' {
                    dot += 1;
                } else {
                    comma += 1;
                }
            }
        }
    }
    if comma > dot {
        NumberFormat::CommaDecimal
    } else {
        NumberFormat::DotDecimal
    }
}

impl fmt::Display for Decimal {
    /// Canonical form: plain digits, `.` decimal point, sign kept.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let neg = self.units < 0;
        let digits = self.units.unsigned_abs().to_string();
        let s = self.scale as usize;
        let body = if s == 0 {
            digits
        } else if digits.len() > s {
            format!(
                "{}.{}",
                &digits[..digits.len() - s],
                &digits[digits.len() - s..]
            )
        } else {
            format!("0.{}{}", "0".repeat(s - digits.len()), digits)
        };
        write!(f, "{}{}", if neg { "-" } else { "" }, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::parse(s).unwrap_or_else(|| panic!("{s}"))
    }

    #[test]
    fn parses_every_grouping_sign_and_currency() {
        assert_eq!(d("1,234.56").to_string(), "1234.56");
        assert_eq!(d("1.234,56").to_string(), "1234.56");
        assert_eq!(d("1,23,456.78").to_string(), "123456.78");
        assert_eq!(d("1'234.56").to_string(), "1234.56");
        assert_eq!(
            Decimal::parse_with("1 234,56", NumberFormat::CommaDecimal)
                .unwrap()
                .to_string(),
            "1234.56"
        );
        assert_eq!(d("(500.00)").to_string(), "-500.00");
        assert_eq!(d("500.00 CR").to_string(), "-500.00");
        assert_eq!(d("500.00-").to_string(), "-500.00");
        assert_eq!(d("$1,000").to_string(), "1000");
        assert_eq!(d("INR 2,500.50").to_string(), "2500.50");
        assert_eq!(d("€ 9,99").to_string(), "9.99");
        assert_eq!(d("١٢٣.٤٥").to_string(), "123.45");
        assert!(Decimal::parse("12a.5").is_none());
        assert!(Decimal::parse("1.2.3,4.5").is_none());
    }

    #[test]
    fn arithmetic_is_exact_and_tolerances_are_in_minor_units() {
        let a = d("0.10").add(&d("0.20"));
        assert_eq!(a.cmp_value(&d("0.3")), Ordering::Equal);
        assert_eq!(d("12.50").mul(&d("3")).to_string(), "37.50");
        assert!(d("100.00").within(&d("100.01"), &Decimal::minor_unit(2)));
        assert!(!d("100.00").within(&d("100.02"), &Decimal::minor_unit(2)));
        assert!(d("1010").within_percent(&d("1000"), 100));
        assert!(!d("1011").within_percent(&d("1000"), 100));
        assert_eq!(
            guess_format(&["1.234,56", "12,00", "3.000"]),
            NumberFormat::CommaDecimal
        );
        assert_eq!(
            guess_format(&["1,234.56", "12.00"]),
            NumberFormat::DotDecimal
        );
    }

    #[test]
    fn saturated_amounts_never_wrap_into_a_passing_check() {
        // qty x rate of absurd model values saturates at i128::MIN; its
        // distance from a real total must not wrap negative and pass.
        let huge = d("-99999999999999999999.999999999999999999");
        let line = huge.mul(&d("99999999999999999999"));
        assert_eq!(line.units, i128::MIN);
        assert_eq!(line.abs().units, i128::MAX);
        assert_eq!(line.neg().units, i128::MAX);
        assert!(!line.within(&d("10.00"), &Decimal::minor_unit(2)));
        assert!(
            !line
                .sub(&d("1"))
                .within(&d("10.00"), &Decimal::minor_unit(2))
        );
        // Values at a scale past 30 compare at their true power of ten (the
        // power was capped at 10^30, so 2.0 at scale 35 read as above 3).
        let two = Decimal::new(2 * 10i128.pow(35), 35);
        assert_eq!(two.cmp_value(&d("3")), Ordering::Less);
        let tiny = d("0.000000000000000001").mul(&d("0.000000000000000001"));
        assert_eq!(tiny.scale, 36);
        assert_eq!(d("1").cmp_value(&tiny), Ordering::Greater);
        assert_eq!(Decimal::new(1, 40).cmp_value(&d("0.01")), Ordering::Less);
    }
}
