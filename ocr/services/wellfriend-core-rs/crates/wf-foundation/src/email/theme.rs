//! The kind of an e-mail (QF-6050, reduced by QF-6120).
//!
//! Every e-mail renders the one Wellfriend design ([`super::render_with`]).
//! A [`Theme`] only names which group of similar e-mails a message belongs
//! to (security codes and sign-in, transactional, account and team,
//! support, product news, people operations, staff alerts), so previews can
//! be grouped and templates can say what they are. It never changes the
//! look: the owner approved one design (2026-11-20), and
//! `every_kind_renders_the_one_design` in `email.rs` fails if a theme
//! changes a byte.

/// The group of similar e-mails a message belongs to.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Theme {
    /// Codes, sign-in, password, sessions, account locks and access.
    Security,
    /// Receipts, invoices, payments, plans, credits and tool results.
    #[default]
    Transactional,
    /// Welcome, organisations, invitations, members, the Startup Program.
    Account,
    /// Support tickets, replies and letters a person wrote.
    Support,
    /// Product news and announcements to subscribers.
    News,
    /// Recruitment, onboarding, the employee portal and payroll.
    People,
    /// Internal staff alerts, digests and inbox notifications.
    Staff,
}

/// QF-6121 (proposal): what a kind may change inside the one design: the
/// kicker mark's colour (light and dark) and the masthead's small label.
/// Nothing else differs between kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Variant {
    pub mark: &'static str,
    pub dark_mark: &'static str,
    pub masthead: &'static str,
}

/// The original variant: the green mark and the site address.
pub const ORIGINAL: Variant = Variant {
    mark: "#19a74b",
    dark_mark: "#5edb8a",
    masthead: "wellfriend.dev",
};

/// Every kind.
pub const ALL: [Theme; 7] = [
    Theme::Security,
    Theme::Transactional,
    Theme::Account,
    Theme::Support,
    Theme::News,
    Theme::People,
    Theme::Staff,
];

impl Theme {
    /// The kind's name.
    pub fn name(self) -> &'static str {
        match self {
            Theme::Security => "security",
            Theme::Transactional => "transactional",
            Theme::Account => "account",
            Theme::Support => "support",
            Theme::News => "news",
            Theme::People => "people",
            Theme::Staff => "staff",
        }
    }

    /// The kind's variant inside the one design (QF-6121 proposal).
    pub fn variant(self) -> Variant {
        match self {
            Theme::Security => Variant { mark: "#101511", dark_mark: "#f4f6f8", masthead: "Account security" },
            Theme::Account => Variant { mark: "#c2410c", dark_mark: "#fb923c", masthead: "wellfriend.dev" },
            Theme::Support => Variant { mark: "#2c5d9b", dark_mark: "#8fb4ea", masthead: "Support" },
            Theme::People => Variant { mark: "#3d4b5c", dark_mark: "#a9b8ca", masthead: "People Operations" },
            Theme::Staff => Variant { mark: "#b45309", dark_mark: "#f0b35a", masthead: "Staff only" },
            Theme::Transactional | Theme::News => ORIGINAL,
        }
    }

    /// The kind an eyebrow names; a template whose eyebrow is shared by
    /// different kinds sets [`super::Email::theme`].
    pub fn for_topic(eyebrow: &str) -> Theme {
        let topic = crate::js::trim(eyebrow).to_ascii_lowercase();
        match topic.as_str() {
            "security" | "sign-in" | "password reset" | "secure document" | "account security" => {
                Theme::Security
            }
            "welcome" | "account" | "organisation" | "organisation chat" | "startup program"
            | "deal rooms" | "invitation" => Theme::Account,
            "support" | "contact" | "blog response" | "message" => Theme::Support,
            "product news" | "news" | "what's new" => Theme::News,
            "recruitment" | "interview" | "onboarding" | "offer of employment" | "employment"
            | "employee portal" | "employee documents" | "employee benefits" | "employee leave"
            | "payroll" | "expenses" | "leave" | "tasks" | "approvals" | "messages"
            | "candidate guide" | "private recruitment record" => Theme::People,
            "operations alert" | "admin alert" | "admin digest" | "contact inbox"
            | "support inbox" | "support reference" | "document tools" | "hr records"
            | "people operations" | "staff" => Theme::Staff,
            _ => Theme::Transactional,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_topics_resolve() {
        let names: std::collections::BTreeSet<_> = ALL.iter().map(|t| t.name()).collect();
        assert_eq!(names.len(), ALL.len());
        assert_eq!(Theme::for_topic(" Security "), Theme::Security);
        assert_eq!(Theme::for_topic("Invoice"), Theme::Transactional);
        assert_eq!(Theme::for_topic("Welcome"), Theme::Account);
        assert_eq!(Theme::for_topic("Support"), Theme::Support);
        assert_eq!(Theme::for_topic("Recruitment"), Theme::People);
        assert_eq!(Theme::for_topic("Operations alert"), Theme::Staff);
        assert_eq!(Theme::for_topic(""), Theme::Transactional);
    }

    /// The mark is a graphic: 3:1 against the sheet in both modes.
    #[test]
    fn every_mark_is_visible() {
        fn luminance(hex: &str) -> f64 {
            let channel = |offset: usize| {
                let value = f64::from(u8::from_str_radix(&hex[offset..offset + 2], 16).unwrap()) / 255.0;
                if value <= 0.039_28 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
        }
        let contrast = |a: &str, b: &str| {
            let (x, y) = (luminance(a), luminance(b));
            (x.max(y) + 0.05) / (x.min(y) + 0.05)
        };
        for theme in ALL {
            let v = theme.variant();
            assert!(contrast(v.mark, "#ffffff") >= 3.0, "{theme:?}");
            assert!(contrast(v.dark_mark, "#111318") >= 3.0, "{theme:?}");
        }
    }
}
