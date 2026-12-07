//! One masking module (QF-3043). Before it, four crates each kept a private
//! e-mail masker (`wf-orgs` invitations, `wf-auth` password reset, `wf-fill-sign`
//! signing landings, `wf-people` recruitment links), each with its own rule.
//! Every masked value the Rust core serves now comes from here:
//!
//! - [`email`]: the employee-workspace rule, `ra•••@gmail.com`;
//! - [`email_as`]: the four established surfaces, each pinned to its
//!   historical output by an [`EmailStyle`] so no customer-visible string
//!   changed when the copies were removed;
//! - [`phone`], [`ip`], [`name`], [`address`], [`card`], [`tax_id`],
//!   [`api_key`] and [`free_text`] for the employee readers.
//!
//! Masking is applied in Rust before serialisation. A browser never receives
//! the full value and masks it itself; an employee sees a full value only
//! through an audited reveal (`wf-work`).

use crate::js;

/// The masking an employee read applies, derived by `wf-work` from the
/// actor's capabilities. The owner's Admin readers use [`MaskPolicy::none`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaskPolicy {
    /// Customer e-mail addresses and phone numbers are masked.
    pub customer_contact: bool,
    /// IP addresses are truncated to their /24 or /48 network.
    pub ip_address: bool,
}

impl MaskPolicy {
    /// Everything masked: the employee default.
    pub const fn all() -> Self {
        Self {
            customer_contact: true,
            ip_address: true,
        }
    }

    /// Nothing masked: the owner's Admin readers.
    pub const fn none() -> Self {
        Self {
            customer_contact: false,
            ip_address: false,
        }
    }

    pub fn email(&self, value: &str) -> String {
        if self.customer_contact {
            email(value)
        } else {
            value.to_owned()
        }
    }

    pub fn phone(&self, value: &str) -> String {
        if self.customer_contact {
            phone(value)
        } else {
            value.to_owned()
        }
    }

    pub fn ip(&self, value: &str) -> String {
        if self.ip_address {
            ip(value)
        } else {
            value.to_owned()
        }
    }
}

const DOTS: &str = "•••";

/// The employee rule: the first two characters of the local part (one when
/// it has two or fewer), then `•••`, then the domain. No `@` hides everything.
pub fn email(value: &str) -> String {
    let value = value.trim();
    let Some((local, domain)) = value.rsplit_once('@') else {
        return DOTS.to_owned();
    };
    let count = local.chars().count();
    let keep = if count > 2 { 2 } else { count.min(1) };
    let shown: String = local.chars().take(keep).collect();
    format!("{shown}{DOTS}@{domain}")
}

/// The four established e-mail maskers, kept byte for byte (QF-3043).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailStyle {
    /// Organisation invitations: the first character, then `***`
    /// (`j***@example.com`); no `@` gives `***`.
    FirstCharStars,
    /// Password reset (`maskEmail` of the TypeScript reset flow): the first
    /// and last UTF-16 unit of the local part (only the first when it has two
    /// or fewer) and 2 to 6 stars; an empty local part or domain is unchanged.
    FirstLastStars,
    /// Signing landings: the first character, one star per UTF-16 unit of the
    /// rest of the local part (at most six), then the last `@` onward; a value
    /// with a line break or without a usable `@` is unchanged.
    SigningStars,
    /// Recruitment links: the first character (or `•`), then `•••`; no `@`
    /// gives `•••`.
    FirstCharDots,
}

pub fn email_as(style: EmailStyle, value: &str) -> String {
    match style {
        EmailStyle::FirstCharStars => match value.split_once('@') {
            Some((local, domain)) => {
                let first: String = local.chars().take(1).collect();
                format!("{first}***@{domain}")
            }
            None => "***".to_owned(),
        },
        EmailStyle::FirstLastStars => {
            let mut parts = value.split('@');
            let local = parts.next().unwrap_or("");
            let domain = parts.next().unwrap_or("");
            if local.is_empty() || domain.is_empty() {
                return value.to_owned();
            }
            let units: Vec<u16> = local.encode_utf16().collect();
            let visible: Vec<u16> = if units.len() <= 2 {
                units.first().copied().into_iter().collect()
            } else {
                vec![units[0], units[units.len() - 1]]
            };
            let hidden = (units.len() as i64 - visible.len() as i64).clamp(2, 6) as usize;
            format!(
                "{}{}@{domain}",
                String::from_utf16_lossy(&visible),
                "*".repeat(hidden)
            )
        }
        EmailStyle::SigningStars => {
            let Some(at) = value.rfind('@') else {
                return value.to_owned();
            };
            let mut chars = value.char_indices();
            let Some((_, first)) = chars.next() else {
                return value.to_owned();
            };
            let first_len = first.len_utf8();
            if at < first_len
                || value[..at].contains('\n')
                || value.contains(['\n', '\r', '\u{2028}', '\u{2029}'])
            {
                return value.to_owned();
            }
            let middle = &value[first_len..at];
            format!(
                "{first}{}{}",
                "*".repeat(js::utf16_len(middle).min(6)),
                &value[at..]
            )
        }
        EmailStyle::FirstCharDots => match value.split_once('@') {
            Some((local, domain)) => {
                format!("{}•••@{domain}", local.chars().next().unwrap_or('•'))
            }
            None => "•••".to_owned(),
        },
    }
}

/// The last four digits (`•••• 4321`); fewer than four digits hide all.
pub fn phone(value: &str) -> String {
    let digits: Vec<char> = value.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 4 {
        return "••••".to_owned();
    }
    let last: String = digits[digits.len() - 4..].iter().collect();
    format!("•••• {last}")
}

/// An IPv4 address to its /24, an IPv6 address to its /48; anything else is hidden.
pub fn ip(value: &str) -> String {
    match value.trim().parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => {
            let [a, b, c, _] = v4.octets();
            format!("{a}.{b}.{c}.0/24")
        }
        Ok(std::net::IpAddr::V6(v6)) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}::/48", s[0], s[1], s[2])
        }
        Err(_) => DOTS.to_owned(),
    }
}

/// The first name and the initial of the last (`Asha R.`).
pub fn name(value: &str) -> String {
    let mut words = value.split_whitespace();
    let Some(first) = words.next() else {
        return String::new();
    };
    match words.last().and_then(|last| last.chars().next()) {
        Some(initial) => format!("{first} {initial}."),
        None => first.to_owned(),
    }
}

/// City and state only.
pub fn address(city: &str, state: &str) -> String {
    [city.trim(), state.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn last_four(value: &str) -> String {
    let kept: Vec<char> = value.chars().filter(char::is_ascii_alphanumeric).collect();
    if kept.len() < 4 {
        return "••••".to_owned();
    }
    let last: String = kept[kept.len() - 4..].iter().collect();
    format!("••••{last}")
}

/// A card number to its last four.
pub fn card(value: &str) -> String {
    last_four(value)
}

/// A tax identifier (PAN, GSTIN) to its last four.
pub fn tax_id(value: &str) -> String {
    last_four(value)
}

/// An API key or token to its prefix: up to the last `_` within the first 12
/// characters (`wf_live_…`), otherwise the first 6 characters.
pub fn api_key(value: &str) -> String {
    let head: String = value.chars().take(12).collect();
    let prefix = match head.rfind('_') {
        Some(at) => head[..=at].to_owned(),
        None => value.chars().take(6).collect(),
    };
    format!("{prefix}…")
}

fn is_email_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-')
}

/// E-mail addresses and phone numbers inside free text replaced by their
/// masked forms; every other character is kept.
pub fn free_text(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut i = 0;
    while i < chars.len() {
        // An e-mail address: a run of local characters, '@', a dotted domain.
        if is_email_char(chars[i]) && (i == 0 || !is_email_char(chars[i - 1])) {
            let mut j = i;
            while j < chars.len() && is_email_char(chars[j]) {
                j += 1;
            }
            if j < chars.len() && chars[j] == '@' {
                let mut k = j + 1;
                while k < chars.len() && (chars[k].is_ascii_alphanumeric() || matches!(chars[k], '.' | '-')) {
                    k += 1;
                }
                while k > j + 1 && chars[k - 1] == '.' {
                    k -= 1;
                }
                let domain: String = chars[j + 1..k].iter().collect();
                if domain.contains('.') && j > i {
                    let found: String = chars[i..k].iter().collect();
                    out.push_str(&email(&found));
                    i = k;
                    continue;
                }
            }
        }
        // A phone number: '+' or a digit, then digits, spaces, dashes and
        // brackets holding 8 to 15 digits.
        if (chars[i] == '+' || chars[i].is_ascii_digit()) && (i == 0 || !chars[i - 1].is_ascii_alphanumeric()) {
            let mut j = i + 1;
            let mut digits = usize::from(chars[i].is_ascii_digit());
            let mut end = j;
            while j < chars.len() && (chars[j].is_ascii_digit() || matches!(chars[j], ' ' | '-' | '(' | ')')) {
                if chars[j].is_ascii_digit() {
                    digits += 1;
                    end = j + 1;
                }
                j += 1;
            }
            if (8..=15).contains(&digits) && (end >= chars.len() || !chars[end].is_ascii_alphanumeric()) {
                let found: String = chars[i..end].iter().collect();
                out.push_str(&phone(&found));
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_employee_email_rule() {
        assert_eq!(email("rahul@gmail.com"), "ra•••@gmail.com");
        assert_eq!(email("ab@x.test"), "a•••@x.test");
        assert_eq!(email("a@x.test"), "a•••@x.test");
        assert_eq!(email("@x.test"), "•••@x.test");
        assert_eq!(email("no-at-sign"), "•••");
        assert!(!email("someone.long@example.com").contains("someone"));
    }

    // The four established surfaces, unchanged (the assertions their crates had).
    #[test]
    fn organisation_invitations_keep_their_mask() {
        assert_eq!(email_as(EmailStyle::FirstCharStars, "jane@example.com"), "j***@example.com");
        assert_eq!(email_as(EmailStyle::FirstCharStars, "noat"), "***");
    }

    #[test]
    fn password_reset_keeps_its_mask() {
        assert_eq!(email_as(EmailStyle::FirstLastStars, "ab@x.test"), "a**@x.test");
        assert_eq!(email_as(EmailStyle::FirstLastStars, "alexander@x.test"), "ar******@x.test");
        assert_eq!(email_as(EmailStyle::FirstLastStars, "abc@x.test"), "ac**@x.test");
        assert_eq!(email_as(EmailStyle::FirstLastStars, "@x.test"), "@x.test");
    }

    #[test]
    fn signing_landings_keep_their_mask() {
        assert_eq!(email_as(EmailStyle::SigningStars, "alice@example.test"), "a****@example.test");
        assert_eq!(email_as(EmailStyle::SigningStars, "averyverylongname@x.io"), "a******@x.io");
        assert_eq!(email_as(EmailStyle::SigningStars, "a@b.c"), "a@b.c");
        assert_eq!(email_as(EmailStyle::SigningStars, "ab@c@d.e"), "a***@d.e");
        assert_eq!(email_as(EmailStyle::SigningStars, "noat"), "noat");
    }

    #[test]
    fn recruitment_links_keep_their_mask() {
        assert_eq!(email_as(EmailStyle::FirstCharDots, "asha@example.com"), "a•••@example.com");
        assert_eq!(email_as(EmailStyle::FirstCharDots, "noat"), "•••");
    }

    #[test]
    fn other_fields() {
        assert_eq!(phone("+91 98765 43210"), "•••• 3210");
        assert_eq!(phone("12"), "••••");
        assert_eq!(ip("203.0.113.77"), "203.0.113.0/24");
        assert_eq!(ip("2001:db8:abcd:12::1"), "2001:db8:abcd::/48");
        assert_eq!(ip("not an ip"), "•••");
        assert_eq!(name("Asha Rao"), "Asha R.");
        assert_eq!(name("Asha"), "Asha");
        assert_eq!(address(" Guwahati ", "Assam"), "Guwahati, Assam");
        assert_eq!(card("4111 1111 1111 1234"), "••••1234");
        assert_eq!(tax_id("ABCDE1234F"), "••••234F");
        assert_eq!(api_key("wf_live_abcdefghijklmnop"), "wf_live_…");
        assert_eq!(api_key("abcdefghijkl"), "abcdef…");
    }

    #[test]
    fn free_text_redacts_contacts_only() {
        let text = "Mail rahul@gmail.com or call +91 98765 43210 about order 2026-11.";
        let masked = free_text(text);
        assert_eq!(masked, "Mail ra•••@gmail.com or call •••• 3210 about order 2026-11.");
        assert_eq!(free_text("No contact here, ticket WF-TKT-1234."), "No contact here, ticket WF-TKT-1234.");
    }

    #[test]
    fn the_policy_masks_by_default_and_never_for_the_owner() {
        let employee = MaskPolicy::all();
        assert_eq!(employee.email("rahul@gmail.com"), "ra•••@gmail.com");
        assert_eq!(employee.phone("9876543210"), "•••• 3210");
        assert_eq!(employee.ip("10.1.2.3"), "10.1.2.0/24");
        let owner = MaskPolicy::none();
        assert_eq!(owner.email("rahul@gmail.com"), "rahul@gmail.com");
        assert_eq!(owner.ip("10.1.2.3"), "10.1.2.3");
    }
}
