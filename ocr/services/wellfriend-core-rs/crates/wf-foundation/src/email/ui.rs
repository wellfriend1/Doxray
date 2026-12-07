//! The Wellfriend e-mail design system (QF-2210, redrawn by QF-5540): one
//! palette and a small set of inline-styled, table-based components every
//! e-mail builds its body from. Each component escapes the text it is given,
//! so customer-supplied values (names, ticket subjects, messages, file
//! names) can be passed straight in. The `*_html` variants take markup the
//! caller already escaped.
//!
//! QF-5540: the components follow the website's brutalist language
//! (`src/app/styles/tokens.css`, `editorial-public.css`): square corners,
//! visible 1px frames in the strong border colour, monospaced uppercase
//! labels, Space Grotesk headings, Manrope copy and one action green.
//!
//! The components work without the `<style>` block (Gmail, Outlook's Word
//! renderer); the block in [`super::render`] only adds the mobile and
//! dark-mode refinements through the `wf-*` classes set here.

use super::escape_text;

// The palette is the site's (`src/app/styles/tokens.css`).

/// Brand green (`--brand`): the kicker mark and success accents.
pub const BRAND: &str = "#19a74b";
/// Kept for callers of the earlier name: the brand green.
pub const GREEN: &str = BRAND;
/// The button green (`--wf-action-green`): 6.7:1 against white text.
pub const ACTION: &str = "#126a37";
/// The button's edge (`--wf-action-green-border`).
pub const ACTION_BORDER: &str = "#0d552c";
/// Links (`--text-link`).
pub const LINK: &str = "#127f39";
/// Headings and values (`--text-primary`).
pub const INK: &str = "#101511";
/// Body copy: darker than the site's secondary ink for long reading.
pub const TEXT: &str = "#28322b";
/// Secondary copy (`--text-secondary`).
pub const MUTED: &str = "#536158";
/// Hairlines between rows (`--border-default`).
pub const LINE: &str = "#dfe7df";
/// Frames around the sheet, panels and tables (`--border-strong`, 3:1).
pub const FRAME: &str = "#829184";
/// The page around the sheet (`--bg-surface`).
pub const CANVAS: &str = "#f5f7f2";
/// The sheet the message is printed on (`--bg-elevated`).
pub const PAPER: &str = "#ffffff";
/// Label cells and the code panel inside the sheet (`--bg-surface`).
pub const SOFT: &str = "#f5f7f2";
/// The body font: the site's Manrope where installed, otherwise the system
/// stack (no web fonts: they do not load in most clients).
pub const FONT: &str = "Manrope,-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,'Helvetica Neue',Arial,sans-serif";
/// The heading font: the site's Space Grotesk where installed.
pub const DISPLAY_FONT: &str = "'Space Grotesk',-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,'Helvetica Neue',Arial,sans-serif";
/// Monospace stack for labels, codes and identifiers.
pub const MONO: &str = "ui-monospace,'SFMono-Regular',Menlo,Consolas,'Liberation Mono','Courier New',monospace";

/// The tone of a [`notice`] or [`status_badge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Success,
    Warning,
    Critical,
    Neutral,
}

impl Tone {
    /// `statusBadge`'s tone names (`success`, `warning`, `danger`, other).
    pub fn from_name(name: &str) -> Tone {
        match name {
            "success" => Tone::Success,
            "warning" => Tone::Warning,
            "danger" | "critical" | "error" => Tone::Critical,
            "info" => Tone::Info,
            _ => Tone::Neutral,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Tone::Info => "info",
            Tone::Success => "success",
            Tone::Warning => "warning",
            Tone::Critical => "critical",
            Tone::Neutral => "neutral",
        }
    }

    /// `(background, border, accent, text)`; every text colour meets 4.5:1
    /// on its background.
    pub fn colours(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Tone::Info => ("#f1f5fb", "#9fb6d6", "#2c5d9b", "#1d3557"),
            Tone::Success => ("#eefaf3", "#8fcaa5", ACTION, "#0f4d2a"),
            Tone::Warning => ("#fdf7e7", "#d9b75c", "#b7791f", "#5c3d00"),
            Tone::Critical => ("#fcf1f1", "#e0a3a3", "#b91c1c", "#6b1414"),
            Tone::Neutral => (SOFT, FRAME, INK, INK),
        }
    }
}

/// Only `https:`, `http:` and `mailto:` links are rendered; anything else
/// (`javascript:`, `data:`, relative paths) is dropped.
pub fn safe_url(url: &str) -> Option<&str> {
    let trimmed = crate::js::trim(url);
    let lower = trimmed.to_ascii_lowercase();
    let length = trimmed.chars().count();
    let allowed = (lower.starts_with("https://") || lower.starts_with("http://")) && length > 8
        || lower.starts_with("mailto:") && length > 7;
    (allowed && !trimmed.chars().any(|c| c.is_control() || c == ' ')).then_some(trimmed)
}

/// A monospaced, uppercase label (the site's eyebrow).
fn label_style(colour: &str) -> String {
    format!(
        "font-family:{MONO};font-size:11px;line-height:1.4;font-weight:700;letter-spacing:1.2px;text-transform:uppercase;color:{colour}"
    )
}

/// A section heading inside the body.
pub fn heading(text: &str) -> String {
    format!(
        r#"<h2 class="wf-ink" style="margin:28px 0 10px;font-family:{DISPLAY_FONT};font-size:18px;line-height:1.3;font-weight:700;color:{INK}">{}</h2>"#,
        escape_text(text)
    )
}

/// A paragraph of plain text.
pub fn paragraph(text: &str) -> String {
    paragraph_html(&escape_text(text))
}

/// A paragraph of markup the caller already escaped (inline `<strong>`,
/// [`link`]).
pub fn paragraph_html(html: &str) -> String {
    format!(
        r#"<p class="wf-text" style="margin:0 0 16px;font-family:{FONT};font-size:16px;line-height:1.65;color:{TEXT}">{html}</p>"#
    )
}

/// A smaller, muted paragraph (fine print, "if this wasn't you").
pub fn small(text: &str) -> String {
    small_html(&escape_text(text))
}

/// [`small`] for markup the caller already escaped.
pub fn small_html(html: &str) -> String {
    format!(
        r#"<p class="wf-muted" style="margin:0 0 16px;font-family:{FONT};font-size:14px;line-height:1.55;color:{MUTED}">{html}</p>"#
    )
}

/// `Hi Ada,` (the first name) or `Hello,`.
pub fn greeting(name: Option<&str>) -> String {
    let first = name
        .map(crate::js::trim)
        .and_then(|name| name.split_whitespace().next())
        .filter(|name| !name.is_empty());
    match first {
        Some(first) => paragraph(&format!("Hi {first},")),
        None => paragraph("Hello,"),
    }
}

/// An inline text link; an unsafe URL renders as its label only.
pub fn link(url: &str, label: &str) -> String {
    match safe_url(url) {
        Some(url) => format!(
            r#"<a class="wf-link" href="{}" style="color:{LINK};font-weight:700;text-decoration:underline">{}</a>"#,
            escape_text(url),
            escape_text(label)
        ),
        None => escape_text(label),
    }
}

/// `<strong>` around escaped text, for use inside [`paragraph_html`].
pub fn strong(text: &str) -> String {
    format!(
        r#"<strong class="wf-ink" style="color:{INK};font-weight:700">{}</strong>"#,
        escape_text(text)
    )
}

/// The one-time code panel: a framed slab with a monospaced label, the code
/// large and selectable as a whole, and an optional caption (the expiry).
pub fn code_block(code: &str, label: &str, caption: Option<&str>) -> String {
    let caption = caption
        .filter(|caption| !caption.is_empty())
        .map(|caption| {
            format!(
                r#"<div class="wf-muted" style="margin-top:12px;font-family:{FONT};font-size:14px;line-height:1.5;color:{MUTED}">{}</div>"#,
                escape_text(caption)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<table class="wf-code wf-frame" role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0" style="margin:8px 0 24px;background:{SOFT};border:1px solid {FRAME};border-top:3px solid {INK}"><tr><td align="left" style="padding:18px 20px 20px"><div class="wf-code-label" style="{label}">{}</div><div class="wf-code-value" style="margin-top:10px;font-family:{MONO};font-size:34px;line-height:1.2;font-weight:700;letter-spacing:8px;color:{INK};-webkit-user-select:all;user-select:all;mso-line-height-rule:exactly">{}</div>{caption}</td></tr></table>"#,
        escape_text(label),
        escape_text(code),
        label = label_style(MUTED),
    )
}

/// QF-6121 (proposal): the code panel of a code e-mail, the same framed
/// slab as [`code_block`] with the code centred and larger.
pub fn hero_code_block(code: &str, label: &str, caption: Option<&str>) -> String {
    let caption = caption
        .filter(|caption| !caption.is_empty())
        .map(|caption| {
            format!(
                r#"<div class="wf-muted" style="margin-top:12px;font-family:{FONT};font-size:14px;line-height:1.5;color:{MUTED}">{}</div>"#,
                escape_text(caption)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<table class="wf-code wf-frame" role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0" style="margin:8px 0 24px;background:{SOFT};border:1px solid {FRAME};border-top:3px solid {INK}"><tr><td align="center" style="padding:22px 20px 24px;text-align:center"><div class="wf-code-label" style="{label}">{}</div><div class="wf-code-value" style="margin-top:12px;font-family:{MONO};font-size:40px;line-height:1.15;font-weight:700;letter-spacing:10px;color:{INK};-webkit-user-select:all;user-select:all;mso-line-height-rule:exactly">{}</div>{caption}</td></tr></table>"#,
        escape_text(label),
        escape_text(code),
        label = label_style(MUTED),
    )
}

/// QF-6121 (proposal): the amount summary of a receipt or invoice: the
/// code panel's slab with a monospaced label, the amount large, and the
/// document's key facts on one line.
pub fn summary(label: &str, amount: &str, facts: &[(&str, &str)]) -> String {
    let facts: Vec<String> = facts
        .iter()
        .filter(|(_, value)| !crate::js::trim(value).is_empty())
        .map(|(name, value)| format!("{} {}", escape_text(name), strong(value)))
        .collect();
    let facts = if facts.is_empty() {
        String::new()
    } else {
        format!(
            r#"<div class="wf-muted" style="margin-top:10px;font-family:{FONT};font-size:14px;line-height:1.5;color:{MUTED}">{}</div>"#,
            facts.join(" &middot; ")
        )
    };
    format!(
        r#"<table class="wf-summary wf-code wf-frame" role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0" style="margin:8px 0 24px;background:{SOFT};border:1px solid {FRAME};border-top:3px solid {INK}"><tr><td style="padding:18px 20px 20px"><div class="wf-code-label" style="{label_css}">{}</div><div class="wf-code-value" style="margin-top:8px;font-family:{DISPLAY_FONT};font-size:34px;line-height:1.15;font-weight:700;color:{INK}">{}</div>{facts}</td></tr></table>"#,
        escape_text(label),
        escape_text(amount),
        label_css = label_style(MUTED),
    )
}

/// The width Outlook's VML button needs for a label.
fn button_width(label: &str) -> usize {
    (label.chars().count() * 10 + 72).clamp(180, 520)
}

/// The primary call to action: a square, framed green button with an arrow,
/// as on the site. Bulletproof: VML for Outlook's Word renderer, a padded
/// link everywhere else. An unsafe URL renders nothing.
pub fn button(url: &str, label: &str) -> String {
    let Some(url) = safe_url(url) else {
        return String::new();
    };
    let href = escape_text(url);
    let text = escape_text(label);
    let width = button_width(label);
    format!(
        r#"<table class="wf-button-table" role="presentation" cellspacing="0" cellpadding="0" border="0" style="margin:12px 0 4px"><tr><td class="wf-button-cell" bgcolor="{ACTION}" style="background:{ACTION};border:1px solid {ACTION_BORDER}"><!--[if mso]><v:rect xmlns:v="urn:schemas-microsoft-com:vml" xmlns:w="urn:schemas-microsoft-com:office:word" href="{href}" style="height:50px;v-text-anchor:middle;width:{width}px" stroke="t" strokecolor="{ACTION_BORDER}" fillcolor="{ACTION}"><w:anchorlock/><center style="color:#ffffff;font-family:'Segoe UI',Arial,sans-serif;font-size:16px;font-weight:bold">{text} &rarr;</center></v:rect><![endif]--><!--[if !mso]><!--><a class="wf-button" href="{href}" style="display:inline-block;padding:16px 24px;font-family:{FONT};font-size:16px;line-height:18px;font-weight:700;color:#ffffff;text-decoration:none;background:{ACTION};mso-padding-alt:0">{text}&nbsp;&nbsp;&rarr;</a><!--<![endif]--></td></tr></table>"#
    )
}

/// The structured details block: a framed spec sheet of label/value rows,
/// labels set as monospaced uppercase on the soft surface. Rows whose value
/// is blank are left out; no rows, no table.
pub fn details(rows: &[(&str, &str)]) -> String {
    let rows: Vec<(&str, &str)> = rows
        .iter()
        .copied()
        .filter(|(_, value)| !crate::js::trim(value).is_empty())
        .collect();
    if rows.is_empty() {
        return String::new();
    }
    let body: String = rows
        .iter()
        .enumerate()
        .map(|(index, (label, value))| {
            let border = if index == 0 {
                String::new()
            } else {
                format!("border-top:1px solid {LINE};")
            };
            format!(
                r#"<tr><td class="wf-detail-label wf-soft wf-muted wf-line" style="{border}padding:12px 14px;width:36%;vertical-align:top;background:{SOFT};border-right:1px solid {LINE};{label}">{}</td><td class="wf-detail-value wf-ink wf-line" style="{border}padding:11px 14px;vertical-align:top;font-family:{FONT};font-size:15px;line-height:1.5;font-weight:600;color:{INK};word-break:break-word">{}</td></tr>"#,
                escape_text(label),
                escape_text(value),
                label = label_style(MUTED),
            )
        })
        .collect();
    format!(
        r#"<table class="wf-details wf-frame" role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0" style="margin:8px 0 24px;border:1px solid {FRAME};border-collapse:collapse">{body}</table>"#
    )
}

/// One line of a [`line_items`] table, already formatted.
#[derive(Debug, Clone, Default)]
pub struct Item {
    pub description: String,
    pub quantity: String,
    pub unit: String,
    pub total: String,
}

/// An invoice-style ledger: item, quantity, unit price and amount, with an
/// optional emphasised total row.
pub fn line_items(items: &[Item], total: Option<(&str, &str)>) -> String {
    if items.is_empty() {
        return String::new();
    }
    let head_cell = |label: &str, align: &str| {
        format!(
            r#"<th class="wf-soft wf-muted wf-line" align="{align}" style="padding:10px 12px;background:{SOFT};border-bottom:1px solid {FRAME};{}">{label}</th>"#,
            label_style(MUTED)
        )
    };
    let cell = |value: &str, align: &str, weight: u16| {
        format!(
            r#"<td class="wf-ink wf-line" align="{align}" style="padding:12px;border-bottom:1px solid {LINE};font-family:{FONT};font-size:14px;line-height:1.5;font-weight:{weight};color:{INK}">{}</td>"#,
            escape_text(value)
        )
    };
    let rows: String = items
        .iter()
        .map(|item| {
            format!(
                "<tr>{}{}{}{}</tr>",
                cell(&item.description, "left", 600),
                cell(&item.quantity, "right", 400),
                cell(&item.unit, "right", 400),
                cell(&item.total, "right", 600)
            )
        })
        .collect();
    let total = total
        .map(|(label, amount)| {
            format!(
                r#"<tr><td class="wf-ink wf-frame" colspan="3" align="right" style="padding:14px 12px;border-top:2px solid {INK};font-family:{FONT};font-size:15px;line-height:1.4;font-weight:700;color:{INK}">{}</td><td class="wf-ink wf-frame" align="right" style="padding:14px 12px;border-top:2px solid {INK};font-family:{DISPLAY_FONT};font-size:17px;line-height:1.4;font-weight:700;color:{INK}">{}</td></tr>"#,
                escape_text(label),
                escape_text(amount)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<table class="wf-items wf-frame" role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0" style="margin:8px 0 24px;border:1px solid {FRAME};border-collapse:collapse"><tr>{}{}{}{}</tr>{rows}{total}</table>"#,
        head_cell("Item", "left"),
        head_cell("Qty", "right"),
        head_cell("Unit price", "right"),
        head_cell("Amount", "right")
    )
}

/// A callout: what happened or what to watch for, in one of the tones.
pub fn notice(tone: Tone, title: Option<&str>, text: &str) -> String {
    notice_html(tone, title, &escape_text(text))
}

/// [`notice`] for a body the caller already escaped.
pub fn notice_html(tone: Tone, title: Option<&str>, body_html: &str) -> String {
    let (background, border, accent, text) = tone.colours();
    let title = title
        .filter(|title| !title.is_empty())
        .map(|title| {
            format!(
                r#"<div style="margin:0 0 6px;{}">{}</div>"#,
                label_style(text),
                escape_text(title)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<table role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0" style="margin:8px 0 24px"><tr><td class="wf-notice wf-notice-{}" style="padding:14px 16px;background:{background};border:1px solid {border};border-left:4px solid {accent};font-family:{FONT};font-size:15px;line-height:1.55;color:{text}">{title}{body_html}</td></tr></table>"#,
        tone.name()
    )
}

/// A quoted message (a support message, a reader's comment): the text is
/// escaped and its line breaks kept.
pub fn quote(text: &str) -> String {
    let lines = escape_text(crate::js::trim(text))
        .replace("\r\n", "\n")
        .replace('\n', "<br>");
    format!(
        r#"<table role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0" style="margin:4px 0 24px"><tr><td class="wf-quote wf-text" style="padding:2px 0 2px 16px;border-left:3px solid {FRAME};font-family:{FONT};font-size:15px;line-height:1.65;color:{TEXT}">{lines}</td></tr></table>"#
    )
}

/// A message a person wrote (a support agent's reply, an admin's note to an
/// employee), set as the e-mail's own paragraphs rather than a quoted box
/// (QF-3500): the text is escaped, blank lines start a new paragraph and
/// single line breaks are kept.
pub fn prose(text: &str) -> String {
    crate::js::trim(text)
        .replace("\r\n", "\n")
        .split("\n\n")
        .map(str::trim)
        .filter(|paragraph| !paragraph.is_empty())
        .map(|paragraph| paragraph_html(&escape_text(paragraph).replace('\n', "<br>")))
        .collect()
}

/// The sign-off of a letter: `Kind regards,` and the signer, with an
/// optional role line under the name (`Founder`).
pub fn sign_off(name: &str, role: Option<&str>) -> String {
    let role = role
        .map(crate::js::trim)
        .filter(|role| !role.is_empty())
        .map(|role| format!("<br>{}", escape_text(role)))
        .unwrap_or_default();
    paragraph_html(&format!("Kind regards,<br>{}{role}", strong(name)))
}

/// The admin's optional reason on an account decision.
pub fn team_note(text: &str) -> String {
    let text = crate::js::trim(text);
    if text.is_empty() {
        return String::new();
    }
    let lines = escape_text(text)
        .replace("\r\n", "\n")
        .replace('\n', "<br>");
    notice_html(Tone::Neutral, Some("Note from our team"), &lines)
}

/// A bulleted list of plain-text items.
pub fn list(items: &[&str]) -> String {
    let items: String = items
        .iter()
        .filter(|item| !crate::js::trim(item).is_empty())
        .map(|item| format!(r#"<li style="margin:0 0 6px">{}</li>"#, escape_text(item)))
        .collect();
    if items.is_empty() {
        return String::new();
    }
    format!(
        r#"<ul class="wf-text" style="margin:0 0 16px;padding-left:22px;font-family:{FONT};font-size:16px;line-height:1.65;color:{TEXT}">{items}</ul>"#
    )
}

/// A hairline between sections.
pub fn divider() -> String {
    format!(
        r#"<table role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0" style="margin:8px 0 24px"><tr><td class="wf-line" style="border-top:1px solid {LINE};font-size:0;line-height:0">&nbsp;</td></tr></table>"#
    )
}

/// A small square tag (`Paid`, `Action needed`), set like the site's labels.
pub fn status_badge(label: &str, tone: Tone) -> String {
    let (background, border, _, text) = tone.colours();
    format!(
        r#"<span class="wf-badge" style="display:inline-block;padding:5px 8px;border:1px solid {border};background:{background};{}">{}</span>"#,
        label_style(text),
        escape_text(label)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_escape_customer_text() {
        let hostile = r#"<script>alert(1)</script> & "quotes" 'single'"#;
        for html in [
            heading(hostile),
            paragraph(hostile),
            small(hostile),
            greeting(Some(hostile)),
            code_block(hostile, hostile, Some(hostile)),
            details(&[(hostile, hostile)]),
            line_items(
                &[Item {
                    description: hostile.into(),
                    quantity: hostile.into(),
                    unit: hostile.into(),
                    total: hostile.into(),
                }],
                Some((hostile, hostile)),
            ),
            notice(Tone::Warning, Some(hostile), hostile),
            quote(hostile),
            team_note(hostile),
            list(&[hostile]),
            status_badge(hostile, Tone::Info),
            link("https://wellfriend.dev", hostile),
            button("https://wellfriend.dev", hostile),
        ] {
            assert!(!html.contains("<script>"), "{html}");
            assert!(!html.contains(r#""quotes""#), "{html}");
        }
    }

    #[test]
    fn links_allow_only_web_and_mail_schemes() {
        assert_eq!(
            safe_url(" https://wellfriend.dev/a "),
            Some("https://wellfriend.dev/a")
        );
        assert_eq!(
            safe_url("mailto:support@wellfriend.dev"),
            Some("mailto:support@wellfriend.dev")
        );
        for unsafe_url in [
            "javascript:alert(1)",
            "JaVaScRiPt:x",
            "data:text/html,x",
            "/relative",
            "https://",
            "https://a b",
            "vbscript:x",
        ] {
            assert_eq!(safe_url(unsafe_url), None, "{unsafe_url}");
        }
        assert_eq!(button("javascript:alert(1)", "Open"), "");
        assert_eq!(link("javascript:alert(1)", "Open"), "Open");
        let button = button("https://x.test/a?b=1&c=2", "Open");
        assert!(button.contains(r#"href="https://x.test/a?b=1&amp;c=2""#));
        assert!(
            button.contains("<v:rect"),
            "Outlook needs the VML button"
        );
    }

    #[test]
    fn details_drop_blank_rows_and_keep_order() {
        assert_eq!(details(&[("A", ""), ("B", "  ")]), "");
        let table = details(&[("Plan", "Pro"), ("Blank", " "), ("Renews", "1 Nov 2026")]);
        assert!(table.find(">Pro<").unwrap() < table.find(">1 Nov 2026<").unwrap());
        assert!(!table.contains("Blank"));
    }

    #[test]
    fn greeting_uses_the_first_name() {
        assert!(greeting(Some("  Ada Lovelace ")).contains(">Hi Ada,<"));
        assert!(greeting(None).contains(">Hello,<"));
        assert!(greeting(Some(" ")).contains(">Hello,<"));
    }

    /// QF-3500: a person's message is the e-mail's own paragraphs, not a
    /// quoted box.
    #[test]
    fn prose_sets_a_written_message_as_paragraphs() {
        let html = prose("  Hi Ada,\r\n\r\nWe fixed <it>.\nThanks & bye\n\n\n");
        assert_eq!(html.matches("<p class=\"wf-text\"").count(), 2);
        assert!(html.contains(">Hi Ada,</p>"));
        assert!(html.contains(">We fixed &lt;it&gt;.<br>Thanks &amp; bye</p>"));
        assert!(!html.contains("<table"), "no box around the message");
        assert_eq!(prose(" \n "), "");
        let signed = sign_off("Priya", Some("Founder"));
        assert!(signed.contains("Kind regards,<br>"));
        assert!(signed.contains(">Priya</strong><br>Founder</p>"));
        assert!(!quote("x").contains("background:"), "a quote is a rule, not a panel");
    }

    #[test]
    fn team_note_is_optional_and_keeps_line_breaks() {
        assert_eq!(team_note("  "), "");
        let note = team_note("Line one\nLine <two>");
        assert!(note.contains("Note from our team"));
        assert!(note.contains("Line one<br>Line &lt;two&gt;"));
    }

    #[test]
    fn tones_have_accessible_text() {
        for tone in [
            Tone::Info,
            Tone::Success,
            Tone::Warning,
            Tone::Critical,
            Tone::Neutral,
        ] {
            let (background, _, _, text) = tone.colours();
            assert!(contrast(background, text) >= 4.5, "{tone:?}");
        }
        assert!(contrast("#ffffff", ACTION) >= 4.5);
        assert!(contrast(CANVAS, LINK) >= 4.5);
        assert!(contrast(CANVAS, TEXT) >= 7.0);
        assert!(contrast("#ffffff", MUTED) >= 4.5);
        assert!(contrast(CANVAS, MUTED) >= 4.5);
        assert!(contrast("#ffffff", TEXT) >= 7.0);
    }

    fn luminance(hex: &str) -> f64 {
        let channel = |offset: usize| {
            let value =
                f64::from(u8::from_str_radix(&hex[offset..offset + 2], 16).unwrap()) / 255.0;
            if value <= 0.039_28 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
    }

    fn contrast(a: &str, b: &str) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }
}
