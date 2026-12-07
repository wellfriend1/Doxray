//! Release 6 (QF-8504): an organisation's own branding on the pages its
//! visitors and signers see: the secure-link entry page and the signing pages.
//!
//! * The logo is an uploaded picture (`Organisation."brandLogoUrl"`,
//!   `/api/organisation-logos/{filename}`), made by the profile picture's
//!   pipeline in `wf-auth` but fitted inside [`LOGO_MAX_WIDTH`] ×
//!   [`LOGO_MAX_HEIGHT`] with its proportions kept, and served without
//!   sign-in because the public pages show it.
//! * The brand colour (`Organisation."brandColor"`) is a `#rrggbb` value. The
//!   pages use it as the accent of the header and the main button; the text
//!   on it is [`ink_for`] (white or black, whichever reads better), so
//!   any colour keeps at least the 4.5:1 contrast of normal text
//!   ([`contrast_ratio`]).
//! * Branding shows only while the organisation has its Team features
//!   ([`crate::team_plan::TEAM_FEATURES_SQL`]); otherwise the pages keep the
//!   Wellfriend look.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sqlx::Row;

/// The widest a stored logo is, in pixels.
pub const LOGO_MAX_WIDTH: u32 = 640;
/// The tallest a stored logo is, in pixels.
pub const LOGO_MAX_HEIGHT: u32 = 240;
/// The public path prefix of stored logos.
pub const LOGO_URL_PREFIX: &str = "/api/organisation-logos/";
/// Black ink, the dark text the pages put on a light brand colour.
pub const DARK_INK: &str = "#000000";
/// White ink, the light text the pages put on a dark brand colour.
pub const LIGHT_INK: &str = "#ffffff";

/// `#rrggbb` in lower case, or `None` for anything else.
pub fn normalise_color(value: &str) -> Option<String> {
    let text = value.trim();
    let hex = text.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("#{}", hex.to_ascii_lowercase()))
}

fn channel(hex: &str, index: usize) -> f64 {
    let value = u8::from_str_radix(&hex[1 + index * 2..3 + index * 2], 16).unwrap_or(0);
    let c = f64::from(value) / 255.0;
    if c <= 0.039_28 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG relative luminance of a `#rrggbb` colour.
pub fn luminance(color: &str) -> f64 {
    0.2126 * channel(color, 0) + 0.7152 * channel(color, 1) + 0.0722 * channel(color, 2)
}

/// WCAG contrast ratio of two `#rrggbb` colours (1 to 21).
pub fn contrast_ratio(a: &str, b: &str) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    let (light, dark) = if x >= y { (x, y) } else { (y, x) };
    (light + 0.05) / (dark + 0.05)
}

/// The text colour on `color`: white or black, whichever contrasts more.
/// One of the two always reaches 4.5:1.
pub fn ink_for(color: &str) -> &'static str {
    if contrast_ratio(color, LIGHT_INK) >= contrast_ratio(color, DARK_INK) {
        LIGHT_INK
    } else {
        DARK_INK
    }
}

/// `logo-<uuid>.webp`: the names of our stored logos.
pub fn valid_logo_filename(value: &str) -> bool {
    value
        .strip_prefix("logo-")
        .and_then(|rest| rest.strip_suffix(".webp"))
        .is_some_and(|middle| {
            (20..=64).contains(&middle.len())
                && middle.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        })
}

/// Where a stored logo lives: `<avatar root>/logos/<filename>`.
pub fn logo_path(root: &Path, filename: &str) -> Option<PathBuf> {
    valid_logo_filename(filename).then(|| root.join("logos").join(filename))
}

/// The stored logo file a `brandLogoUrl` names, when it is one of ours.
pub fn logo_filename_from_url(value: Option<&str>) -> Option<String> {
    let rest = value?.split('?').next()?.strip_prefix(LOGO_URL_PREFIX)?;
    valid_logo_filename(rest).then(|| rest.to_owned())
}

/// The public JSON of a brand: `{ organisationName, logoUrl, color, ink }`,
/// or `None` without a logo or a colour.
pub fn brand_json(name: &str, logo_url: Option<&str>, color: Option<&str>) -> Option<Value> {
    let logo = logo_filename_from_url(logo_url).map(|file| format!("{LOGO_URL_PREFIX}{file}"));
    let color = color.and_then(normalise_color);
    if logo.is_none() && color.is_none() {
        return None;
    }
    let ink = color.as_deref().map(ink_for);
    Some(json!({ "organisationName": name, "logoUrl": logo, "color": color, "ink": ink }))
}

/// The branding the public pages of the organisation (its row id) show, or
/// `None` when it has none or its Team features are off.
pub async fn organisation_branding<'e, E>(
    executor: E,
    organisation_id: &str,
) -> Result<Option<Value>, sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    let row = sqlx::query(&format!(
        r#"SELECT o.name, o."brandLogoUrl", o."brandColor" FROM "Organisation" o
           WHERE o.id = $1 AND {}"#,
        crate::team_plan::TEAM_FEATURES_SQL
    ))
    .bind(organisation_id)
    .fetch_optional(executor)
    .await?;
    Ok(row.and_then(|row| {
        brand_json(
            &row.get::<String, _>("name"),
            row.get::<Option<String>, _>("brandLogoUrl").as_deref(),
            row.get::<Option<String>, _>("brandColor").as_deref(),
        )
    }))
}

// ---- QF-9272: hiding the Wellfriend mark ------------------------------------------------
//
// `Organisation."hideWellfriendMark"` (personal and shared organisations) asks
// the secure-link entry page and the signing pages to leave out the
// Wellfriend mark in their page chrome. It applies at render time only while
// the link owner or sender has `Feature::WellfriendMarkRemoval` (D1 and up,
// a Team seat counting as D3 in its organisation), so a downgrade shows the
// mark again with no change to the data. Certificates of completion, audit
// trails, validation and verification pages never read it.

/// The pure rule: the setting is on and the owner's tier includes the feature.
pub fn mark_hidden(setting_on: bool, owner_tier: crate::plan_features::Tier) -> bool {
    setting_on
        && crate::plan_features::feature_allowed(
            crate::plan_features::Feature::WellfriendMarkRemoval,
            owner_tier,
            false,
        )
}

/// Whether the page of a link or request owned by `owner_user_id` in
/// `organisation_id` hides the Wellfriend mark. Any failure (including a
/// database without the column yet) answers `false`: the mark shows and the
/// page never fails because of it.
pub async fn wellfriend_mark_hidden(
    pool: &sqlx::PgPool,
    owner_user_id: Option<&str>,
    organisation_id: Option<&str>,
) -> bool {
    let (Some(owner), Some(organisation)) = (
        owner_user_id.filter(|id| !id.is_empty()),
        organisation_id.filter(|id| !id.is_empty()),
    ) else {
        return false;
    };
    let setting: Result<Option<bool>, sqlx::Error> =
        sqlx::query_scalar(r#"SELECT "hideWellfriendMark" FROM "Organisation" WHERE id = $1"#)
            .bind(organisation)
            .fetch_optional(pool)
            .await;
    match setting {
        Ok(Some(true)) => {}
        Ok(_) => return false,
        Err(error) => {
            tracing::warn!(event = "wellfriend_mark_read_failed", error = %error, "wellfriend_mark_read_failed");
            return false;
        }
    }
    match crate::plan_features::effective_developer_tier_pool(pool, owner, Some(organisation)).await {
        Ok(effective) => mark_hidden(true, effective.tier),
        Err(error) => {
            tracing::warn!(event = "wellfriend_mark_tier_failed", error = %error, "wellfriend_mark_tier_failed");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wellfriend_mark_hides_only_with_the_setting_and_d1() {
        use crate::plan_features::Tier;
        assert!(!mark_hidden(false, Tier::D3), "the setting is off");
        assert!(!mark_hidden(true, Tier::Free), "Free shows the mark even with the setting on");
        assert!(mark_hidden(true, Tier::D1));
        assert!(mark_hidden(true, Tier::D3));
    }

    #[test]
    fn colours_are_six_digit_hex() {
        assert_eq!(normalise_color(" #1A7F5A ").as_deref(), Some("#1a7f5a"));
        for bad in ["1a7f5a", "#1a7f5", "#1a7f5ag", "red", "#1a7f5a00", ""] {
            assert!(normalise_color(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn ink_always_reads_on_the_brand_colour() {
        for color in [
            "#000000", "#ffffff", "#ffcc00", "#1a7f5a", "#777777", "#0055ff", "#ff0000", "#00ff00",
            "#808080", "#767676",
        ] {
            let ink = ink_for(color);
            assert!(contrast_ratio(color, ink) >= 4.5, "{color} {ink}");
        }
        // Every colour of a 16-step grid: white or black always reaches 4.5:1
        // (the worst case, where both are equal, is about 4.58:1).
        for r in (0..=255).step_by(15) {
            for g in (0..=255).step_by(15) {
                for b in (0..=255).step_by(15) {
                    let color = format!("#{r:02x}{g:02x}{b:02x}");
                    assert!(contrast_ratio(&color, ink_for(&color)) >= 4.5, "{color}");
                }
            }
        }
        assert_eq!(ink_for("#ffcc00"), DARK_INK);
        assert_eq!(ink_for("#0b3d2e"), LIGHT_INK);
    }

    #[test]
    fn logos_are_ours_only() {
        assert!(valid_logo_filename(
            "logo-0f8e2c1a-1111-4222-8333-944455556666.webp"
        ));
        assert!(!valid_logo_filename(
            "avatar-0f8e2c1a-1111-4222-8333-944455556666.webp"
        ));
        assert!(!valid_logo_filename("logo-../../etc/passwd.webp"));
        assert_eq!(
            logo_filename_from_url(Some(
                "/api/organisation-logos/logo-0f8e2c1a-1111-4222-8333-944455556666.webp"
            ))
            .as_deref(),
            Some("logo-0f8e2c1a-1111-4222-8333-944455556666.webp")
        );
        assert!(logo_filename_from_url(Some("https://example.com/logo.png")).is_none());
        assert!(brand_json("Acme", None, None).is_none());
        let brand = brand_json("Acme", None, Some("#FFCC00")).unwrap();
        assert_eq!(brand["color"], "#ffcc00");
        assert_eq!(brand["ink"], DARK_INK);
        assert_eq!(brand["logoUrl"], Value::Null);
    }
}
