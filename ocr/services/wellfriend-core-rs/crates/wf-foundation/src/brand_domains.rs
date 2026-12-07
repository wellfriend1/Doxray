//! Brand email domains (QF-9490).
//!
//! The owner's rule: nobody creates a Wellfriend account with an address on the
//! company's own domains, or on any subdomain of them, except an admin creating
//! that user from the Admin panel. Every code path that writes a `User` row asks
//! [`refuses_creation`] with its [`CreationOrigin`] before it writes. Signing in
//! to an account that already exists does not ask: this is a creation rule.
//!
//! The list is `shared/brand-domains.json`, the one file Rust, Go
//! (`internal/brandmail`) and TypeScript (`src/lib/brand-domains.ts`) read. All
//! three normalise the domain the same way (the WHATWG host parser, UTS 46:
//! case, full-width and ideographic forms, ignored characters and percent
//! escapes fold to ASCII; trailing dots drop) and agree on
//! `shared/brand-domain-vectors.json`. The address may carry a display name or
//! several mailboxes: every domain after an `@` in the text is checked.

use std::sync::OnceLock;

use url::Host;

const BRAND_DOMAINS_JSON: &str = include_str!("../../../../../shared/brand-domains.json");

/// The registered error code (`shared/error-codes.json`).
pub const ACCOUNT_EMAIL_DOMAIN_RESERVED_CODE: &str = "ACCOUNT_EMAIL_DOMAIN_RESERVED";
/// The registry message: it names no domain and no rule.
pub const ACCOUNT_EMAIL_DOMAIN_RESERVED_MESSAGE: &str =
    "This email address cannot be used to create an account. Use a different email address.";

/// Who is creating the user. Only the Admin panel's create-user route may pass
/// [`CreationOrigin::AdminPanel`]; the QF-9490 guard fails on any other file
/// that names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreationOrigin {
    SelfService,
    AdminPanel,
}

/// The fold used when the host parser refuses the text: full-width ASCII and
/// the ideographic full stops become ASCII, ignored characters drop.
fn fold_unparsed(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '­' | '​'..='‍' | '⁠' | '﻿'))
        .map(|c| match c {
            '。' | '．' | '｡' => '.',
            '！'..='～' => char::from_u32(u32::from(c) - 0xfee0).unwrap_or(c),
            _ => c,
        })
        .collect()
}

/// One domain, folded to lower-case ASCII without a trailing dot.
fn normalise_domain(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('.');
    let mapped = match Host::parse(trimmed) {
        Ok(Host::Domain(domain)) => domain,
        _ => fold_unparsed(trimmed),
    };
    mapped.trim_end_matches('.').to_ascii_lowercase()
}

fn brand_domains() -> &'static [String] {
    static DOMAINS: OnceLock<Vec<String>> = OnceLock::new();
    DOMAINS.get_or_init(|| {
        let parsed: serde_json::Value = serde_json::from_str(BRAND_DOMAINS_JSON)
            .expect("shared/brand-domains.json is valid JSON");
        let list: Vec<String> = parsed
            .get("brandDomains")
            .and_then(serde_json::Value::as_array)
            .expect("shared/brand-domains.json lists brandDomains")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .map(normalise_domain)
            .filter(|domain| !domain.is_empty())
            .collect();
        assert!(
            !list.is_empty(),
            "shared/brand-domains.json lists no brand domain"
        );
        list
    })
}

/// Whether the domain is a brand domain or one of its subdomains.
pub fn is_brand_domain(domain: &str) -> bool {
    let domain = normalise_domain(domain);
    brand_domains().iter().any(|brand| {
        domain == *brand
            || domain
                .strip_suffix(brand.as_str())
                .is_some_and(|rest| rest.ends_with('.'))
    })
}

/// Whether any mailbox in `raw` (an address, or text with a display name or
/// several addresses) is on a brand domain.
pub fn is_brand_domain_email(raw: &str) -> bool {
    raw.split(|c: char| {
        c.is_whitespace() || matches!(c, '<' | '>' | '"' | ',' | ';' | '(' | ')' | '[' | ']')
    })
    .filter(|token| token.contains('@'))
    .any(|token| token.split('@').skip(1).any(is_brand_domain))
}

/// The one question every user-creating path asks before it writes: true when
/// the creation must be refused with [`ACCOUNT_EMAIL_DOMAIN_RESERVED_CODE`].
pub fn refuses_creation(raw: &str, origin: CreationOrigin) -> bool {
    origin == CreationOrigin::SelfService && is_brand_domain_email(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../../shared/brand-domain-vectors.json"
        ))
        .expect("the shared vectors are valid JSON")
    }

    fn cases(key: &str) -> Vec<String> {
        vectors()[key]
            .as_array()
            .expect("the vectors list the cases")
            .iter()
            .map(|case| case.as_str().expect("a case is a string").to_owned())
            .collect()
    }

    #[test]
    fn every_blocked_vector_is_refused_for_self_service() {
        let blocked = cases("blocked");
        assert!(blocked.len() >= 30);
        for email in blocked {
            assert!(
                is_brand_domain_email(&email),
                "{email:?} must be a brand address"
            );
            assert!(
                refuses_creation(&email, CreationOrigin::SelfService),
                "{email:?}"
            );
        }
    }

    #[test]
    fn every_allowed_vector_is_accepted() {
        let allowed = cases("allowed");
        assert!(allowed.len() >= 15);
        for email in allowed {
            assert!(
                !is_brand_domain_email(&email),
                "{email:?} must not be a brand address"
            );
            assert!(
                !refuses_creation(&email, CreationOrigin::SelfService),
                "{email:?}"
            );
        }
    }

    #[test]
    fn the_admin_panel_origin_is_the_only_exemption() {
        for email in cases("blocked") {
            assert!(
                !refuses_creation(&email, CreationOrigin::AdminPanel),
                "{email:?}"
            );
        }
    }

    #[test]
    fn the_shared_list_names_the_company_domains() {
        let domains = brand_domains();
        assert!(domains.iter().any(|domain| domain == "wellfriend.dev"));
        assert!(
            domains
                .iter()
                .all(|domain| !domain.ends_with('.') && domain.is_ascii())
        );
    }
}
