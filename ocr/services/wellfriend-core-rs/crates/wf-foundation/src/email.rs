//! Shared e-mail rendering: the one Wellfriend e-mail layout ([`render`],
//! mirrored by `renderWellfriendEmail` in `src/lib/email/templates.ts` for
//! the admin previews and the parity oracles), its components ([`ui`]), the
//! plain-text alternative ([`email_text`]) and the helpers of
//! `src/lib/email/sanitize.ts` (`sanitizeUserHtml`, `htmlToText`,
//! `normalizeRecipients`).
//!
//! RC2-11: this is the only copy; domain crates call it.
//! QF-2210: one layout for every e-mail (the `Simple` preset is the same
//! layout written as a letter: no heading, a sign-off); domain templates
//! build their bodies from [`ui`] instead of hand-written markup.
//! QF-5540: the layout is the website's brutalist sheet: a masthead (logo,
//! wordmark, site address) on the surface colour, a white sheet in a square
//! 1px frame with the site's stacked-paper tabs above it, a monospaced
//! kicker, a Space Grotesk heading, the message, one square green button
//! with an arrow, and a footer with the legal entity, the site, Help, Terms
//! and Privacy, the support-ticket line and why the reader got the message.
//! Every link points at `https://wellfriend.dev` ([`canonical_links`]).
//! QF-6120: every e-mail is this one design. [`Email::theme`] names the
//! kind of e-mail ([`theme`]) for previews and grouping only; it never
//! changes the look. QF-6051: no footer names the business's legal form.

use std::sync::OnceLock;

use crate::js;

pub mod plan;
pub mod theme;
pub mod ui;

const LOGO_SIZE_PX: u32 = 28;

/// The public site every e-mail links to (QF-5540: never a retired host).
pub const SITE_URL: &str = "https://wellfriend.dev";
/// The footer's Help link: the support centre.
pub const HELP_URL: &str = "https://wellfriend.dev/support";
/// The hosted logo (the site's own asset; no other image is loaded).
pub const LOGO_URL: &str = "https://wellfriend.dev/wellfriend-logo.png";
/// Hosts that once served the product. Links to them are rewritten to
/// [`SITE_URL`] by [`canonical_links`].
pub const RETIRED_HOSTS: [&str; 2] = ["documents.wellfriend.dev", "www.wellfriend.dev"];

/// The "why you received this" line when a template gives none.
pub const DEFAULT_FOOTER: &str = "You received this email because it concerns your Wellfriend account.";
/// Where every e-mail sends the reader for help: the contact form opens a
/// support ticket for anyone, with or without an account (QF-3500).
pub const SUPPORT_TICKET_URL: &str = "https://wellfriend.dev/contact";
/// The help line every e-mail ends with (QF-3500: support is by ticket).
pub const HELP_LINE: &str = "Need help? Open a support ticket at https://wellfriend.dev/contact. We will never ask for your password or a sign-in code.";
/// The name every footer signs with (QF-3500). QF-6051: never the
/// business's legal form; the owner is never named, and where a letter is
/// signed for the business the role is `Founder`.
pub const BRAND_NAME: &str = "Wellfriend";

pub use theme::Theme;

/// `WellfriendEmailPayload["preset"]`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// `emailTemplatePresetForKind("transactional")`, the default: the title
    /// is the heading of the card.
    #[default]
    Branded,
    /// The same layout written as a letter: no heading, a sign-off with
    /// `signature_name`.
    Simple,
}

/// `WellfriendEmailPayload`. Empty strings behave as absent values, as the
/// TypeScript `||` and truthiness checks do.
#[derive(Debug, Default, Clone)]
pub struct Email<'a> {
    pub title: &'a str,
    pub preheader: Option<&'a str>,
    pub eyebrow: &'a str,
    pub body_html: &'a str,
    pub action_url: Option<&'a str>,
    pub action_label: Option<&'a str>,
    pub code: Option<&'a str>,
    pub footer_note: Option<&'a str>,
    pub preset: Preset,
    pub signature_name: Option<&'a str>,
    /// The kind of e-mail (QF-6050). QF-6120: a classification only; every
    /// kind renders the same design. `None` follows the eyebrow
    /// ([`Theme::for_topic`]).
    pub theme: Option<Theme>,
}

/// Layout options added after [`Email`] (kept separate so every existing
/// `Email { .. }` literal keeps compiling): the code panel's label and
/// caption.
#[derive(Debug, Default, Clone, Copy)]
pub struct Extras<'a> {
    /// The label above the code (default `Your code`).
    pub code_label: Option<&'a str>,
    /// The line under the code, normally its expiry.
    pub code_caption: Option<&'a str>,
    /// Body markup placed after the code panel (the "never share it" and
    /// "didn't ask for this?" lines of a code e-mail), so the code sits right
    /// under the sentence that says where to enter it.
    pub after_code_html: Option<&'a str>,
    /// The e-mail preferences page for optional mail (digests, reader
    /// notifications): the footer adds a "Manage email preferences" link.
    /// Transactional and security mail leaves it out.
    pub preferences_url: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct Rendered {
    pub html: String,
    pub text: String,
}

/// One sample of an e-mail kind for the preview catalogue: every crate that
/// sends mail exposes `email_previews() -> Vec<Preview>` (pure, sample data,
/// no database), and `wf-core-bin`'s `email_previews` test checks them all
/// against the design rules and writes them out for review.
#[derive(Debug, Clone)]
pub struct Preview {
    /// `<crate>/<kind>`, e.g. `auth/sign-in-code`.
    pub key: String,
    pub subject: String,
    pub html: String,
    pub text: String,
}

impl Preview {
    pub fn new(key: impl Into<String>, subject: impl Into<String>, rendered: Rendered) -> Self {
        Preview {
            key: key.into(),
            subject: subject.into(),
            html: rendered.html,
            text: rendered.text,
        }
    }
}

/// `escapeText(value)` of `templates.ts`.
pub fn escape_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// `appUrl()` of `templates.ts`: the base of e-mail links, trailing slashes
/// removed. QF-5540: a retired product host becomes [`SITE_URL`].
pub fn email_app_url() -> String {
    let base = crate::origins::app_url()
        .unwrap_or_else(|| SITE_URL.to_owned())
        .trim_end_matches('/')
        .to_owned();
    canonical_links(&base)
}

/// QF-5540: every `https://` (or `http://`) link to a retired product host
/// points at [`SITE_URL`] instead, in both parts of an e-mail.
pub fn canonical_links(text: &str) -> String {
    let mut out = text.to_owned();
    for host in RETIRED_HOSTS {
        for scheme in ["https://", "http://"] {
            out = out.replace(&format!("{scheme}{host}"), SITE_URL);
        }
    }
    out
}

/// The patterns run on the linear-time `regex` engine (QF-4472):
/// [`crate::js_regex`] keeps their JavaScript meaning, and no pattern here
/// needs backtracking, so crafted input can never make one slow.
fn regex(slot: &'static OnceLock<regex::Regex>, source: &str, flags: &str) -> &'static regex::Regex {
    slot.get_or_init(|| crate::js_regex::literal(source, flags))
}

fn replace_all(regex: &regex::Regex, text: &str, replacement: &str) -> String {
    replace_with(regex, text, |_| replacement.to_owned())
}

/// `text.replace(regex, (match, ...groups) => …)` for a global regex.
fn replace_with(
    regex: &regex::Regex,
    text: &str,
    mut replacement: impl FnMut(&regex::Captures) -> String,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in regex.captures_iter(text) {
        let range = found.get(0).expect("group 0").range();
        out.push_str(&text[last..range.start]);
        out.push_str(&replacement(&found));
        last = range.end;
    }
    out.push_str(&text[last..]);
    out
}

/// `(href|src)\s*=\s*(["'])\s*javascript:[^"']*\2` without the
/// backreference: one branch per quote, which matches exactly the same text.
const JS_URL_PATTERN: &str =
    r#"(href|src)\s*=\s*(?:"\s*javascript:[^"']*"|'\s*javascript:[^"']*')"#;

/// `(href|src)\s*=\s*(["'])\s*data:(?!image\/(?:png|jpeg|jpg|gif|webp);base64,)[^"']*\2`
/// without the backreference and the lookahead: the URL body is captured
/// (group 2 or 3) and [`strip_unsafe_data_url`] keeps the allowed images.
const DATA_URL_PATTERN: &str = r#"(href|src)\s*=\s*(?:"\s*data:([^"']*)"|'\s*data:([^"']*)')"#;

/// The negative lookahead of the data URL rule: an allowed image stays,
/// anything else is removed.
fn strip_unsafe_data_url(found: &regex::Captures) -> String {
    static SAFE: OnceLock<regex::Regex> = OnceLock::new();
    let body = found
        .get(2)
        .or_else(|| found.get(3))
        .map_or("", |m| m.as_str());
    if regex(&SAFE, r"^image\/(?:png|jpeg|jpg|gif|webp);base64,", "i").is_match(body) {
        found[0].to_owned()
    } else {
        String::new()
    }
}

fn some(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

/// `sanitizeUserHtml(html)`.
pub fn sanitize_user_html(html: &str) -> String {
    static BLOCKED: OnceLock<regex::Regex> = OnceLock::new();
    static EVENTS: OnceLock<regex::Regex> = OnceLock::new();
    static JS_URL: OnceLock<regex::Regex> = OnceLock::new();
    static DATA_URL: OnceLock<regex::Regex> = OnceLock::new();
    static STYLE: OnceLock<regex::Regex> = OnceLock::new();
    let mut safe = js::utf16_slice(html, 120_000);
    safe = replace_all(
        regex(
            &BLOCKED,
            r"<\/?(?:script|iframe|object|embed|meta|link|base|form|input|button|textarea|select|option|video|audio|source|svg|math)[^>]*>",
            "i",
        ),
        &safe,
        "",
    );
    safe = replace_all(
        regex(
            &EVENTS,
            r#"\s+on[a-z]+\s*=\s*("[^"]*"|'[^']*'|[^\s>]+)"#,
            "i",
        ),
        &safe,
        "",
    );
    safe = replace_all(regex(&JS_URL, JS_URL_PATTERN, "i"), &safe, "");
    safe = replace_with(
        regex(&DATA_URL, DATA_URL_PATTERN, "i"),
        &safe,
        strip_unsafe_data_url,
    );
    replace_all(
        regex(
            &STYLE,
            r#"expression\s*\(|url\s*\(\s*['"]?javascript:"#,
            "i",
        ),
        &safe,
        "",
    )
}

/// The body sanitizer of the layout (`sanitizeEmailBody` in
/// `templates.ts`): blocked elements are removed as [`sanitize_user_html`]
/// does, but event handlers, `javascript:`/unsafe `data:` URLs and CSS
/// expressions are only stripped inside tags. Text between tags (escaped
/// customer text such as `pay online=now`) is never touched, so it can
/// neither be eaten nor take a following closing tag with it (QF-2211).
pub fn sanitize_email_body(html: &str) -> String {
    static BLOCKED: OnceLock<regex::Regex> = OnceLock::new();
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    static EVENTS: OnceLock<regex::Regex> = OnceLock::new();
    static JS_URL: OnceLock<regex::Regex> = OnceLock::new();
    static DATA_URL: OnceLock<regex::Regex> = OnceLock::new();
    static STYLE: OnceLock<regex::Regex> = OnceLock::new();
    let safe = js::utf16_slice(html, 120_000);
    let safe = replace_all(
        regex(
            &BLOCKED,
            r"<\/?(?:script|iframe|object|embed|meta|link|base|form|input|button|textarea|select|option|video|audio|source|svg|math)\b[^>]*>",
            "i",
        ),
        &safe,
        "",
    );
    let events = regex(
        &EVENTS,
        r#"\s+on[a-z]+\s*=\s*("[^"]*"|'[^']*'|[^\s>]+)"#,
        "i",
    );
    let js_url = regex(&JS_URL, JS_URL_PATTERN, "i");
    let data_url = regex(&DATA_URL, DATA_URL_PATTERN, "i");
    let style = regex(
        &STYLE,
        r#"expression\s*\(|url\s*\(\s*['"]?javascript:"#,
        "i",
    );
    replace_with(regex(&TAG, r"<[a-zA-Z][^>]*>", ""), &safe, |found| {
        let mut tag = found[0].to_owned();
        tag = replace_all(events, &tag, "");
        tag = replace_all(js_url, &tag, "");
        tag = replace_with(data_url, &tag, strip_unsafe_data_url);
        replace_all(style, &tag, "")
    })
}

/// `htmlToText(html)`.
pub fn html_to_text(html: &str) -> String {
    static BR: OnceLock<regex::Regex> = OnceLock::new();
    static P: OnceLock<regex::Regex> = OnceLock::new();
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    static SPACE_NL: OnceLock<regex::Regex> = OnceLock::new();
    static NL_SPACE: OnceLock<regex::Regex> = OnceLock::new();
    static RUNS: OnceLock<regex::Regex> = OnceLock::new();
    let mut text = sanitize_user_html(html);
    text = replace_all(regex(&BR, r"<br\s*\/?>", "i"), &text, "\n");
    text = replace_all(regex(&P, r"<\/p>", "i"), &text, "\n\n");
    text = replace_all(regex(&TAG, r"<[^>]+>", ""), &text, " ");
    text = text
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"");
    text = replace_all(regex(&SPACE_NL, r"\s+\n", ""), &text, "\n");
    text = replace_all(regex(&NL_SPACE, r"\n\s+", ""), &text, "\n");
    text = replace_all(regex(&RUNS, r"[ \t]{2,}", ""), &text, " ");
    js::trim(&text).to_owned()
}

/// The most of a rendered e-mail [`email_text`] reads (UTF-16 units).
pub const EMAIL_TEXT_MAX_UNITS: usize = 2_000_000;

/// The plain-text alternative of an e-mail body (`emailText` in
/// `templates.ts`): source whitespace collapses as a browser would, block
/// elements become line breaks, links keep their address (`label (url)`),
/// list items become `- ` lines and table rows become `Label: Value` (two
/// cells) or `a · b · c` (more), so details and line items stay readable.
pub fn email_text(html: &str) -> String {
    static COMMENT: OnceLock<regex::Regex> = OnceLock::new();
    static STYLE_BLOCK: OnceLock<regex::Regex> = OnceLock::new();
    static SPACE: OnceLock<regex::Regex> = OnceLock::new();
    static LINK: OnceLock<regex::Regex> = OnceLock::new();
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    static BR: OnceLock<regex::Regex> = OnceLock::new();
    static LI: OnceLock<regex::Regex> = OnceLock::new();
    static BLOCK: OnceLock<regex::Regex> = OnceLock::new();
    static ROW: OnceLock<regex::Regex> = OnceLock::new();
    static CELL: OnceLock<regex::Regex> = OnceLock::new();
    static RUNS: OnceLock<regex::Regex> = OnceLock::new();
    static BLANKS: OnceLock<regex::Regex> = OnceLock::new();
    let tag = regex(&TAG, r"<[^>]+>", "");
    // QF-4472: a bounded input (a rendered e-mail is far smaller).
    let html = &js::utf16_slice(html, EMAIL_TEXT_MAX_UNITS);
    let mut text = replace_all(regex(&COMMENT, r"<!--[\s\S]*?-->", ""), html, "");
    text = replace_all(
        regex(&STYLE_BLOCK, r"<style[\s\S]*?<\/style>", "i"),
        &text,
        "",
    );
    text = replace_all(regex(&SPACE, r"\s+", ""), &text, " ");
    text = replace_with(
        regex(
            &LINK,
            // `(["'])([\s\S]*?)\1` as one branch per quote (no
            // backreference): the href is group 1 or 2, the label group 3.
            r#"<a\b[^>]*?\bhref\s*=\s*(?:"([\s\S]*?)"|'([\s\S]*?)')[^>]*>([\s\S]*?)<\/a>"#,
            "i",
        ),
        &text,
        |found| {
            let href = found
                .get(1)
                .or_else(|| found.get(2))
                .map_or("", |m| m.as_str());
            let inner = found.get(3).map_or("", |m| m.as_str());
            let label = replace_all(tag, inner, "");
            let label = js::trim(&label);
            if label.is_empty() {
                href.to_owned()
            } else if label == href || format!("mailto:{label}") == href {
                label.to_owned()
            } else {
                format!("{label} ({href})")
            }
        },
    );
    text = replace_all(regex(&BR, r"<br\s*\/?>", "i"), &text, "\n");
    text = replace_all(regex(&LI, r"<li\b[^>]*>", "i"), &text, "\n- ");
    text = replace_all(
        regex(&BLOCK, r"<\/(?:p|h[1-6]|table|ul|ol)>", "i"),
        &text,
        "\n\n",
    );
    text = replace_all(regex(&ROW, r"<\/(?:tr|div)>", "i"), &text, "\n");
    text = replace_all(regex(&CELL, r"<\/t[dh]>", "i"), &text, "\t");
    text = replace_all(tag, &text, "");
    text = text
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let runs = regex(&RUNS, r"[ \t]+", "");
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            if line.contains('\t') {
                let cells: Vec<&str> = line
                    .split('\t')
                    .map(js::trim)
                    .filter(|cell| !cell.is_empty())
                    .collect();
                if cells.len() == 2 {
                    format!("{}: {}", cells[0], cells[1])
                } else {
                    cells.join(" · ")
                }
            } else {
                js::trim(&replace_all(runs, line, " ")).to_owned()
            }
        })
        .collect();
    let joined = replace_all(regex(&BLANKS, r"\n{3,}", ""), &lines.join("\n"), "\n\n");
    js::trim(&joined).to_owned()
}

/// `normalizeEmail(input)`: `trim().toLowerCase()`.
pub fn normalize_email(input: &str) -> String {
    js::trim(input).to_lowercase()
}

/// `isValidEmail(input)`: `/^[^\s@<>]+@[^\s@<>]+\.[^\s@<>]+$/` on the
/// normalised address.
pub fn is_valid_email(input: &str) -> bool {
    static EMAIL: OnceLock<regex::Regex> = OnceLock::new();
    regex(&EMAIL, r"^[^\s@<>]+@[^\s@<>]+\.[^\s@<>]+$", "")
        .find(&normalize_email(input))
        .is_some()
}

/// `normalizeRecipients(input)`: lower-cased, de-duplicated addresses in
/// order; `Err` carries the message of the `Error` TypeScript throws.
pub fn normalize_recipients(raw: &[String]) -> Result<Vec<String>, String> {
    static BREAKS: OnceLock<regex::Regex> = OnceLock::new();
    let mut recipients: Vec<String> = Vec::new();
    for value in raw {
        let email = normalize_email(value);
        if email.is_empty() || recipients.contains(&email) {
            continue;
        }
        if !is_valid_email(&email) {
            return Err(format!("Invalid recipient: {email}"));
        }
        // `rejectHeaderInjection(email, "recipient")`.
        if regex(&BREAKS, r"\r|\n|%0a|%0d", "i").find(&email).is_some() {
            return Err("recipient contains invalid line breaks.".to_owned());
        }
        recipients.push(email);
    }
    Ok(recipients)
}

/// `input.split(/[\n,;]+/g)` for `normalizeRecipients` given a string. The
/// empty items JavaScript yields (blank input, leading or trailing
/// separators) are dropped: `normalizeRecipients` skips them anyway.
pub fn split_recipients(input: &str) -> Vec<String> {
    input
        .split(['\n', ',', ';'])
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The `<style>` block: resets, the phone layout and the dark palette. Every
/// rule is a refinement; the inline styles alone give the light layout.
const STYLE: &str = r#"<style>
:root{color-scheme:light dark;supported-color-schemes:light dark}
body,table,td,a{-webkit-text-size-adjust:100%;-ms-text-size-adjust:100%}
table,td{mso-table-lspace:0pt;mso-table-rspace:0pt}
table{border-collapse:collapse}
img{border:0;outline:none;text-decoration:none;-ms-interpolation-mode:bicubic}
a[x-apple-data-detectors],#MessageViewBody a{color:inherit!important;text-decoration:none!important}
u+#body a{color:inherit;text-decoration:none}
.wf-button:hover{background:#0e5a2e!important}
@media only screen and (max-width:640px){
.wf-outer{padding-left:12px!important;padding-right:12px!important}
}
@media only screen and (max-width:480px){
.wf-sheet-pad{padding-left:20px!important;padding-right:20px!important}
.wf-title{font-size:26px!important;line-height:1.18!important}
.wf-site{display:none!important}
.wf-button-table{width:100%!important}
.wf-button-cell,.wf-button{display:block!important;text-align:center!important}
.wf-details tr,.wf-details td{display:block!important;width:auto!important;border-right:0!important}
.wf-detail-label{padding:10px 14px 4px!important}
.wf-detail-value{border-top:0!important;padding:4px 14px 12px!important}
.wf-code-value{font-size:28px!important;letter-spacing:5px!important}
}
@media (prefers-color-scheme:dark){
.wf-bg{background:#050607!important}
.wf-sheet{background:#111318!important}
.wf-frame{border-color:#4a525d!important}
.wf-line{border-color:#2a2f37!important}
.wf-soft{background:#0b0c0f!important}
.wf-ink{color:#f4f6f8!important}
.wf-text{color:#c8cdd5!important}
.wf-muted{color:#9aa3af!important}
.wf-link{color:#8be9ad!important}
.wf-code{background:#0b0c0f!important;border-color:#4a525d!important;border-top-color:#f4f6f8!important}
.wf-code-label{color:#9aa3af!important}
.wf-code-value{color:#f4f6f8!important}
.wf-quote{border-color:#4a525d!important;color:#c8cdd5!important}
.wf-notice{background:#14161b!important;color:#e4e7eb!important;border-color:#4a525d!important}
.wf-badge{background:#14161b!important;color:#e4e7eb!important;border-color:#4a525d!important}
.wf-mark{background:#5edb8a!important}
}
[data-ogsc] .wf-ink{color:#f4f6f8!important}
[data-ogsc] .wf-text{color:#c8cdd5!important}
[data-ogsc] .wf-muted{color:#9aa3af!important}
[data-ogsc] .wf-link{color:#8be9ad!important}
[data-ogsb] .wf-bg{background:#050607!important}
[data-ogsb] .wf-sheet{background:#111318!important}
[data-ogsb] .wf-soft{background:#0b0c0f!important}
</style>
<!--[if mso]><style>body,table,td,p,a,h1,h2,div,span,li{font-family:'Segoe UI',Arial,sans-serif!important}.wf-code-value{font-family:Consolas,'Courier New',monospace!important}</style><![endif]-->"#;

/// Padding after the preheader so clients do not pull body text into the
/// inbox preview.
const PREHEADER_PAD: &str = "&#8199;&#65279;&#847; &#8199;&#65279;&#847; &#8199;&#65279;&#847; &#8199;&#65279;&#847; &#8199;&#65279;&#847; &#8199;&#65279;&#847; &#8199;&#65279;&#847; &#8199;&#65279;&#847; &#8199;&#65279;&#847; &#8199;&#65279;&#847; &#8199;&#65279;&#847; &#8199;&#65279;&#847;";

/// Bare `<p>` tags from callers that still write their own markup get the
/// body paragraph style.
fn style_bare_paragraphs(html: &str) -> String {
    html.replace(
        "<p>",
        &format!(
            r#"<p style="margin:0 0 16px;font-family:{};font-size:16px;line-height:1.6">"#,
            ui::FONT
        ),
    )
}

/// `renderWellfriendEmail(payload)`: [`render_with`] without extras.
pub fn render(payload: &Email<'_>) -> Rendered {
    render_with(payload, &Extras::default())
}

/// One of the stacked-paper tabs above the sheet (the site's hero frame):
/// a 5px strip, framed on three sides, inset from the sheet's edges.
fn sheet_tab(inset: u32) -> String {
    use ui::{FRAME, PAPER};
    format!(
        r#"<tr><td style="padding:0 {inset}px"><table role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0"><tr><td class="wf-sheet wf-frame" height="5" style="height:5px;font-size:0;line-height:0;background:{PAPER};border:1px solid {FRAME};border-bottom:0">&nbsp;</td></tr></table></td></tr>"#
    )
}

/// The Wellfriend e-mail (QF-5540): the website's brutalist sheet.
///
/// On the surface colour: the masthead (logo, wordmark and the site
/// address). Then two stacked-paper tabs and the white sheet in a square
/// 1px frame: a monospaced kicker with the green mark and the topic over a
/// hairline, the Space Grotesk heading, the message (greeting, short
/// paragraphs, the structured details block, the code panel), one square
/// green button with an arrow and its copy-the-link fallback. Under the
/// sheet, the footer: the site, Help, Terms and Privacy as a monospaced
/// link row, why the reader got the message, the support-ticket line, the
/// preferences link for optional mail and the sender (QF-6051: never the
/// legal form). QF-6120: one design for every kind of e-mail.
///
/// Table-based, inline-styled and 600px wide (fixed for Outlook through
/// conditional comments), with phone and dark refinements in the style
/// block; no web fonts, no tracking and no image but the site's logo. The
/// text part is written for reading, not stripped from the HTML.
pub fn render_with(payload: &Email<'_>, extras: &Extras<'_>) -> Rendered {
    use ui::{CANVAS, DISPLAY_FONT, FONT, FRAME, INK, LINE, LINK, MONO, MUTED, PAPER, TEXT};

    let simple = payload.preset == Preset::Simple;
    let safe_body = style_bare_paragraphs(&sanitize_email_body(payload.body_html));
    let preheader = some(payload.preheader).unwrap_or(payload.title);
    let title = escape_text(payload.title);
    let action = some(payload.action_url)
        .and_then(ui::safe_url)
        .zip(some(payload.action_label));
    let code_label = some(extras.code_label).unwrap_or("Your code");
    let code_caption = some(extras.code_caption);
    let employment = is_employment(payload.eyebrow);
    let eyebrow = if payload.eyebrow.is_empty() {
        "Account"
    } else {
        payload.eyebrow
    };
    let footer = some(payload.footer_note).unwrap_or(DEFAULT_FOOTER);
    let brand = if employment {
        "Wellfriend People Operations"
    } else {
        BRAND_NAME
    };
    let signature = some(payload.signature_name).unwrap_or("The Wellfriend team");
    let preferences = some(extras.preferences_url).and_then(ui::safe_url);
    let label = |colour: &str| {
        format!(
            "font-family:{MONO};font-size:11px;line-height:1.4;font-weight:700;letter-spacing:1.2px;text-transform:uppercase;color:{colour}"
        )
    };

    let heading = if simple {
        String::new()
    } else {
        format!(
            r#"<tr><td class="wf-sheet-pad" style="padding:28px 36px 0"><h1 class="wf-title wf-ink" style="margin:0;font-family:{DISPLAY_FONT};font-size:32px;line-height:1.14;font-weight:700;letter-spacing:-0.4px;color:{INK}">{title}</h1></td></tr>"#
        )
    };
    // QF-6121 (proposal): the kind's mark colour and masthead label, and
    // the code centred and larger in a code e-mail.
    let variant = theme_of(payload).variant();
    let mark = variant.mark;
    let style = STYLE.replace(
        ".wf-mark{background:#5edb8a!important}",
        &format!(".wf-mark{{background:{}!important}}", variant.dark_mark),
    );
    let code_block = some(payload.code)
        .map(|code| ui::hero_code_block(code, code_label, code_caption))
        .unwrap_or_default();
    let after_code = some(extras.after_code_html)
        .map(|html| style_bare_paragraphs(&sanitize_email_body(html)))
        .unwrap_or_default();
    let sign_off = if simple {
        ui::paragraph_html(&format!("Kind regards,<br>{}", ui::strong(signature)))
    } else {
        String::new()
    };
    let action_block = action.map_or_else(String::new, |(url, label)| {
        format!(
            r#"{}<p class="wf-muted" style="margin:14px 0 0;font-family:{FONT};font-size:13px;line-height:1.55;color:{MUTED}">Button not working? Paste this link into your browser:<br><a class="wf-link" href="{href}" style="color:{LINK};word-break:break-all">{href}</a></p>"#,
            ui::button(url, label),
            href = escape_text(url),
        )
    });
    // The sender: Wellfriend, or Wellfriend People Operations on
    // employment mail (QF-6051: never the legal form).
    let strong = |name: &str| {
        format!(r#"<strong class="wf-ink" style="color:{INK};font-weight:700">{name}</strong>"#)
    };
    let (brand_html, brand_text) = (strong(brand), brand.to_owned());
    let preferences_line = preferences.map_or_else(String::new, |url| {
        format!(
            r#"<p class="wf-muted" style="margin:0 0 10px;color:{MUTED}"><a class="wf-link" href="{}" style="color:{LINK};text-decoration:underline">Manage email preferences</a> to choose which of these emails you get.</p>"#,
            escape_text(url)
        )
    });
    let footer_link = |href: &str, text: &str| {
        format!(
            r#"<a class="wf-ink" style="color:{INK};text-decoration:none" href="{href}">{text}</a>"#
        )
    };
    let footer_links = [
        footer_link(SITE_URL, "wellfriend.dev"),
        footer_link(HELP_URL, "Help"),
        footer_link(&format!("{SITE_URL}/terms"), "Terms"),
        footer_link(&format!("{SITE_URL}/privacy"), "Privacy"),
    ]
    .join(r#"<span class="wf-muted" style="color:#9aa89e">&nbsp;&nbsp;/&nbsp;&nbsp;</span>"#);
    let tabs = [sheet_tab(28), sheet_tab(14)].concat();
    let html = format!(
        r#"<!doctype html>
<html lang="en" xmlns="http://www.w3.org/1999/xhtml" xmlns:v="urn:schemas-microsoft-com:vml" xmlns:o="urn:schemas-microsoft-com:office:office">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="X-UA-Compatible" content="IE=edge">
<meta name="x-apple-disable-message-reformatting">
<meta name="format-detection" content="telephone=no,date=no,address=no,email=no,url=no">
<meta name="color-scheme" content="light dark">
<meta name="supported-color-schemes" content="light dark">
<title>{title}</title>
<!--[if mso]><noscript><xml><o:OfficeDocumentSettings><o:PixelsPerInch>96</o:PixelsPerInch></o:OfficeDocumentSettings></xml></noscript><![endif]-->
{style}
</head>
<body id="body" class="wf-bg" style="margin:0;padding:0;width:100%;background-color:{CANVAS}">
<div style="display:none;font-size:1px;line-height:1px;max-height:0;max-width:0;opacity:0;overflow:hidden;mso-hide:all">{preheader}{PREHEADER_PAD}</div>
<table class="wf-bg" role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0" bgcolor="{CANVAS}" style="background-color:{CANVAS}">
<tr><td class="wf-outer" align="center" style="padding:28px 24px 8px">
<!--[if mso]><table role="presentation" width="600" cellspacing="0" cellpadding="0" border="0"><tr><td><![endif]-->
<table class="wf-mail-card" role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0" style="width:100%;max-width:600px;margin:0 auto">
<tr><td style="padding:0 0 18px">
<table role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0"><tr>
<td style="width:{LOGO_SIZE_PX}px;vertical-align:middle"><a href="{SITE_URL}" style="text-decoration:none"><img src="{LOGO_URL}" width="{LOGO_SIZE_PX}" height="{LOGO_SIZE_PX}" alt="Wellfriend" style="display:block;width:{LOGO_SIZE_PX}px;height:{LOGO_SIZE_PX}px;border:0;font-family:{FONT};font-size:12px;color:{INK}"></a></td>
<td class="wf-ink" aria-hidden="true" style="padding-left:10px;vertical-align:middle;font-family:{DISPLAY_FONT};font-size:19px;line-height:1.2;font-weight:700;letter-spacing:-0.2px;color:{INK}">Wellfriend</td>
<td class="wf-muted wf-site" align="right" style="vertical-align:middle;{site_label}">{masthead}</td>
</tr></table>
</td></tr>
{tabs}<tr><td class="wf-sheet wf-frame" bgcolor="{PAPER}" style="background:{PAPER};border:1px solid {FRAME}">
<table role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0">
<tr><td class="wf-sheet-pad" style="padding:22px 36px 0">
<table role="presentation" width="100%" cellspacing="0" cellpadding="0" border="0"><tr><td class="wf-line" style="padding:0 0 14px;border-bottom:1px solid {LINE}">
<table role="presentation" cellspacing="0" cellpadding="0" border="0"><tr><td class="wf-mark" width="8" height="8" bgcolor="{mark}" style="width:8px;height:8px;font-size:0;line-height:0;background:{mark}">&nbsp;</td><td class="wf-muted" style="padding-left:10px;{eyebrow_label}">{eyebrow}</td></tr></table>
</td></tr></table>
</td></tr>
{heading}
<tr><td class="wf-text wf-sheet-pad" style="padding:20px 36px 32px;font-family:{FONT};font-size:16px;line-height:1.65;color:{TEXT}">
{safe_body}
{code_block}{after_code}{sign_off}{action_block}
</td></tr>
</table>
</td></tr>
<tr><td style="padding:22px 0 36px;font-family:{FONT};font-size:13px;line-height:1.6;color:{MUTED}">
<p style="margin:0 0 14px;{links_label}">{footer_links}</p>
<p class="wf-muted" style="margin:0 0 10px;color:{MUTED}">{footer_text}</p>
<p class="wf-muted" style="margin:0 0 10px;color:{MUTED}">Need help? <a class="wf-link" href="{SUPPORT_TICKET_URL}" style="color:{LINK};text-decoration:underline">Open a support ticket</a>. We will never ask for your password or a sign-in code.</p>
{preferences_line}<p class="wf-muted" style="margin:0;color:{MUTED}">{brand_html}</p>
</td></tr>
</table>
<!--[if mso]></td></tr></table><![endif]-->
</td></tr>
</table>
</body>
</html>"#,
        preheader = escape_text(preheader),
        eyebrow = escape_text(eyebrow),
        footer_text = escape_text(footer),
        site_label = label(MUTED),
        masthead = escape_text(variant.masthead),
        eyebrow_label = label(MUTED),
        links_label = label(INK),
    );

    let mut parts: Vec<String> = Vec::new();
    if !simple {
        parts.push(payload.title.to_owned());
    }
    parts.push(email_text(&safe_body));
    if let Some(code) = some(payload.code) {
        parts.push(match code_caption {
            Some(caption) => format!("{code_label}: {code}\n{caption}"),
            None => format!("{code_label}: {code}"),
        });
    }
    parts.push(email_text(&after_code));
    if simple {
        parts.push(format!("Kind regards,\n{signature}"));
    }
    if let Some((url, label)) = action {
        parts.push(format!("{label}: {url}"));
    }
    let preferences_text = preferences
        .map(|url| format!("Manage email preferences: {url}\n"))
        .unwrap_or_default();
    parts.push(format!(
        "--\n{footer}\n{HELP_LINE}\n{preferences_text}{brand_text} · {SITE_URL}\n{FOOTER_LINKS_TEXT}"
    ));
    Rendered {
        html: canonical_links(&html),
        text: canonical_links(&join_truthy(parts)),
    }
}

/// The kind of a payload: its own, or the one its eyebrow names. It never
/// changes the look (QF-6120).
pub fn theme_of(payload: &Email<'_>) -> Theme {
    payload
        .theme
        .unwrap_or_else(|| Theme::for_topic(payload.eyebrow))
}

/// The footer's link row in the text part.
pub const FOOTER_LINKS_TEXT: &str = "Help: https://wellfriend.dev/support · Terms: https://wellfriend.dev/terms · Privacy: https://wellfriend.dev/privacy";

/// The People Operations sender line for employment mail (the eyebrow names
/// recruitment, onboarding or employment).
fn is_employment(eyebrow: &str) -> bool {
    static EMPLOYMENT: OnceLock<regex::Regex> = OnceLock::new();
    regex(
        &EMPLOYMENT,
        "(employment|recruitment|employee|onboarding|interview|offer|people operations)",
        "i",
    )
    .find(eyebrow)
    .is_some()
}

/// `parts.filter(Boolean).join("\n\n")`.
fn join_truthy(parts: Vec<String>) -> String {
    parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// QF-5846: a count as a reader expects it, `48250` as `48,250`.
pub fn count_text(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if value < 0 {
        out.push('-');
    }
    for (index, c) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn counts_have_thousands_separators() {
        assert_eq!(super::count_text(0), "0");
        assert_eq!(super::count_text(999), "999");
        assert_eq!(super::count_text(48_250), "48,250");
        assert_eq!(super::count_text(1_234_567), "1,234,567");
        assert_eq!(super::count_text(-5_000), "-5,000");
    }

    use super::*;

    #[test]
    fn sanitizer_matches_the_typescript_patterns() {
        assert_eq!(
            sanitize_user_html(
                r#"<p onclick="x()">a</p><script>b</script><a href='javascript:y'>c</a>"#
            ),
            "<p>a</p>b<a >c</a>"
        );
        assert_eq!(
            sanitize_user_html(
                r#"<img src="data:image/png;base64,AA"><img src="data:text/html,x">"#
            ),
            r#"<img src="data:image/png;base64,AA"><img >"#
        );
        assert_eq!(
            html_to_text("<p>Hello&nbsp;<b>you</b></p><p>Two<br>lines</p>"),
            "Hello you\nTwo\nlines"
        );
    }

    #[test]
    fn recipients_normalise_like_typescript() {
        let raw = split_recipients("A@Example.test, a@example.test;\nb@example.test,,");
        assert_eq!(
            normalize_recipients(&raw).unwrap(),
            ["a@example.test", "b@example.test"]
        );
        assert_eq!(
            normalize_recipients(&["nope".to_owned()]).unwrap_err(),
            "Invalid recipient: nope"
        );
    }

    fn sample() -> Rendered {
        let body = [
            ui::greeting(Some("Ada")),
            ui::paragraph("Your plan changed."),
            ui::details(&[("Plan", "Pro"), ("Renews", "1 Nov 2026")]),
            ui::notice(ui::Tone::Warning, Some("Heads up"), "Check your card."),
            ui::list(&["One", "Two"]),
            ui::paragraph_html(&format!(
                "Read the {}.",
                ui::link("https://wellfriend.dev/terms?a=1&b=2", "terms")
            )),
        ]
        .concat();
        render_with(
            &Email {
                title: "Your plan changed",
                preheader: Some("Pro is active"),
                eyebrow: "Billing",
                body_html: &body,
                action_url: Some("https://x.test/a?b=1&c=2"),
                action_label: Some("Open billing"),
                code: Some("123456"),
                footer_note: Some("You get this because you manage billing."),
                ..Email::default()
            },
            &Extras {
                code_label: Some("Your sign-in code"),
                code_caption: Some("It expires in 10 minutes."),
                after_code_html: Some(&ui::small("Never share this code.")),
                preferences_url: None,
            },
        )
    }

    #[test]
    fn the_layout_is_email_safe() {
        let html = sample().html;
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains(r#"<meta name="color-scheme" content="light dark">"#));
        assert!(html.contains("max-width:600px"));
        assert!(html.contains(r#"<!--[if mso]><table role="presentation" width="600""#));
        assert!(html.contains(">Pro is active&#8199;"), "preheader first");
        assert!(html.contains(r#"href="https://x.test/a?b=1&amp;c=2""#));
        assert!(html.contains("<v:rect"), "bulletproof button");
        assert!(html.contains(">Your sign-in code<") && html.contains(">123456<"));
        assert!(html.contains(">It expires in 10 minutes.<"));
        assert!(html.contains("You get this because you manage billing."));
        assert!(html.contains(r#"href="https://wellfriend.dev/contact""#), "support by ticket");
        assert!(!html.contains("mailto:support@wellfriend.dev"));
        assert!(!html.to_lowercase().contains("proprietor"), "no legal form (QF-6051)");
        assert!(
            !html.contains("Manage email preferences"),
            "transactional mail has no preferences link"
        );
        // QF-5540: the website's brutalist sheet: square frame, stacked
        // tabs, monospaced kicker, footer links, no rounded corners.
        assert!(html.contains(r##"class="wf-sheet wf-frame" bgcolor="#ffffff""##), "the framed sheet");
        assert!(html.contains("border:1px solid #829184"), "the strong frame colour");
        assert!(!html.contains("border-radius"), "square corners only");
        assert_eq!(html.matches(r#"height="5""#).count(), 2, "two stacked tabs");
        assert!(html.contains(r#"alt="Wellfriend""#), "the logo has alt text");
        assert!(html.contains(r#"src="https://wellfriend.dev/wellfriend-logo.png""#));
        assert_eq!(html.matches("<img").count(), 1, "the logo is the only image");
        assert!(html.contains(">Billing<"));
        assert!(html.contains("wf-mail-card"));
        for link in [
            r#"href="https://wellfriend.dev""#,
            r#"href="https://wellfriend.dev/support">Help<"#,
            r#"href="https://wellfriend.dev/terms">Terms<"#,
            r#"href="https://wellfriend.dev/privacy">Privacy<"#,
        ] {
            assert!(html.contains(link), "footer link {link}");
        }
        assert!(!html.contains("@import") && !html.contains("fonts.googleapis"));
        assert_eq!(
            html.matches("class=\"wf-button\"").count(),
            1,
            "one primary button"
        );
        assert!(html.contains("&nbsp;&nbsp;&rarr;</a>"), "the button carries the site's arrow");
    }

    #[test]
    fn the_text_part_reads_as_a_letter() {
        assert_eq!(
            sample().text,
            "Your plan changed\n\nHi Ada,\n\nYour plan changed.\n\nPlan: Pro\nRenews: 1 Nov 2026\n\nHeads up\nCheck your card.\n\n- One\n- Two\n\nRead the terms (https://wellfriend.dev/terms?a=1&b=2).\n\nYour sign-in code: 123456\nIt expires in 10 minutes.\n\nNever share this code.\n\nOpen billing: https://x.test/a?b=1&c=2\n\n--\nYou get this because you manage billing.\nNeed help? Open a support ticket at https://wellfriend.dev/contact. We will never ask for your password or a sign-in code.\nWellfriend · https://wellfriend.dev\nHelp: https://wellfriend.dev/support · Terms: https://wellfriend.dev/terms · Privacy: https://wellfriend.dev/privacy"
        );
    }

    /// QF-6121 (proposal): a kind changes only its mark colour and its
    /// masthead label; with those put back, every kind renders the same
    /// bytes as the original variant.
    #[test]
    fn every_kind_renders_the_one_design() {
        let base = Email {
            title: "Your code",
            eyebrow: "Security",
            body_html: &ui::paragraph_html(&ui::link("https://wellfriend.dev/a", "a link")),
            action_url: Some("https://wellfriend.dev/go"),
            action_label: Some("Go"),
            code: Some("123456"),
            ..Email::default()
        };
        let extras = Extras {
            preferences_url: Some("https://wellfriend.dev/dashboard/account/profile"),
            ..Extras::default()
        };
        let plain = render_with(&base, &extras);
        assert!(plain.html.contains(r#"<table class="wf-mail-card" role="presentation""#));
        assert_eq!(plain.html.matches(r#"height="5""#).count(), 2, "the stacked tabs");
        let original = render_with(&Email { theme: Some(Theme::Transactional), ..base.clone() }, &extras);
        for theme in theme::ALL {
            let themed = render_with(&Email { theme: Some(theme), ..base.clone() }, &extras);
            let v = theme.variant();
            let o = theme::ORIGINAL;
            let html = themed
                .html
                .replace(&format!("bgcolor=\"{}\" style=\"width:8px;height:8px;font-size:0;line-height:0;background:{}\"", v.mark, v.mark), &format!("bgcolor=\"{}\" style=\"width:8px;height:8px;font-size:0;line-height:0;background:{}\"", o.mark, o.mark))
                .replace(&format!(".wf-mark{{background:{}!important}}", v.dark_mark), &format!(".wf-mark{{background:{}!important}}", o.dark_mark))
                .replace(&format!(">{}</td>\n</tr></table>", v.masthead), &format!(">{}</td>\n</tr></table>", o.masthead));
            assert_eq!(html, original.html, "{theme:?} changed more than its mark and label");
            assert_eq!(themed.text, original.text, "{theme:?} changed the text");
        }
        assert!(plain.html.contains("letter-spacing:10px"), "a code e-mail has the large code");
        assert_eq!(theme_of(&base), Theme::Security);
    }

    /// QF-5540: links to a retired product host point at the site.
    #[test]
    fn retired_hosts_become_the_site() {
        let rendered = render(&Email {
            title: "T",
            body_html: &ui::paragraph_html(&ui::link(
                "https://documents.wellfriend.dev/dashboard?a=1",
                "Open",
            )),
            action_url: Some("https://documents.wellfriend.dev/dashboard"),
            action_label: Some("Open dashboard"),
            ..Email::default()
        });
        assert!(!rendered.html.contains("documents.wellfriend.dev"));
        assert!(!rendered.text.contains("documents.wellfriend.dev"));
        assert!(rendered.html.contains(r#"href="https://wellfriend.dev/dashboard?a=1""#));
        assert!(rendered.text.contains("Open dashboard: https://wellfriend.dev/dashboard"));
        assert_eq!(canonical_links("http://www.wellfriend.dev/x"), "https://wellfriend.dev/x");
    }

    #[test]
    fn customer_text_cannot_inject_markup_or_links() {
        let rendered = render(&Email {
            title: "<img src=x onerror=alert(1)>",
            preheader: Some("\"><script>x</script>"),
            eyebrow: "<b>eyebrow</b>",
            body_html: r#"<p onclick="steal()">Hi</p><script>alert(1)</script><a href="javascript:alert(1)">x</a>"#,
            action_url: Some("javascript:alert(1)"),
            action_label: Some("Open"),
            footer_note: Some("<i>footer</i>"),
            ..Email::default()
        });
        assert!(!rendered.html.contains("<script>"));
        assert!(!rendered.html.contains("<img src=x"));
        assert!(!rendered.html.contains("onclick"));
        assert!(!rendered.html.contains("javascript:"));
        assert!(!rendered.html.contains("<b>eyebrow</b>"));
        assert!(
            !rendered.html.contains("class=\"wf-button\""),
            "unsafe action dropped"
        );
        assert!(!rendered.text.contains("Open:"));
    }

    #[test]
    fn the_letter_variant_has_no_heading_and_signs_off() {
        let simple = render(&Email {
            title: "Hi",
            body_html: "<p>Body</p>",
            preset: Preset::Simple,
            signature_name: Some("Ann from Support"),
            ..Email::default()
        });
        assert!(!simple.html.contains("<h1"));
        assert!(simple.html.contains("Kind regards,<br>"));
        assert!(simple.html.contains(">Ann from Support</strong>"));
        assert!(
            simple.html.contains(r#"<p style="margin:0 0 16px;"#),
            "bare <p> styled"
        );
        assert_eq!(
            simple.text,
            format!(
                "Body\n\nKind regards,\nAnn from Support\n\n--\n{DEFAULT_FOOTER}\n{HELP_LINE}\n{BRAND_NAME} · https://wellfriend.dev\n{FOOTER_LINKS_TEXT}"
            )
        );
        let branded = render(&Email {
            title: "Hi",
            body_html: "<p>Body</p>",
            ..Email::default()
        });
        assert!(branded.html.contains("<h1"));
        assert!(!branded.html.contains("Kind regards"));
    }

    #[test]
    fn escaped_customer_text_survives_the_body_sanitizer() {
        let body = [
            ui::paragraph("Pay online=now or onboard=true </p> <script>"),
            ui::quote("x onclick=1\ny"),
            r#"<p onclick="steal()" style="color:red">a</p><a href="javascript:alert(1)">b</a><img src="data:text/html,x"><iframe src="https://x.test"></iframe><SCRIPT>bad()</SCRIPT>"#.to_owned(),
        ]
        .concat();
        let safe = sanitize_email_body(&body);
        assert!(safe.contains("Pay online=now or onboard=true &lt;/p&gt; &lt;script&gt;</p>"));
        assert!(safe.contains("x onclick=1<br>y</td>"));
        assert!(safe.contains(r#"<p style="color:red">a</p><a >b</a><img >"#));
        assert!(
            !safe.contains("<iframe") && !safe.contains("<SCRIPT>") && !safe.contains("onclick=\"")
        );
        let rendered = render(&Email {
            title: "T",
            body_html: &ui::paragraph("Turn the online=true flag off"),
            ..Email::default()
        });
        assert!(rendered.text.contains("Turn the online=true flag off"));
    }

    #[test]
    fn employment_mail_signs_as_people_operations() {
        let rendered = render(&Email {
            title: "Interview scheduled",
            eyebrow: "Recruitment",
            body_html: "<p>Body</p>",
            ..Email::default()
        });
        assert!(
            rendered
                .html
                .contains(">Wellfriend People Operations</strong>")
        );
        assert!(
            rendered
                .text
                .ends_with(&format!("Wellfriend People Operations · https://wellfriend.dev\n{FOOTER_LINKS_TEXT}"))
        );
    }

    /// QF-3500: optional mail carries the preferences link in both parts;
    /// an unsafe preferences URL is dropped.
    #[test]
    fn optional_mail_links_to_the_preferences() {
        let email = Email {
            title: "Mentions",
            body_html: "<p>Body</p>",
            ..Email::default()
        };
        let rendered = render_with(
            &email,
            &Extras {
                preferences_url: Some("https://wellfriend.dev/dashboard/account/profile"),
                ..Extras::default()
            },
        );
        assert!(rendered.html.contains(
            r#"href="https://wellfriend.dev/dashboard/account/profile" style="color:#127f39;text-decoration:underline">Manage email preferences</a>"#
        ));
        assert!(rendered.text.contains(
            "Manage email preferences: https://wellfriend.dev/dashboard/account/profile\nWellfriend · https://wellfriend.dev"
        ));
        let unsafe_url = render_with(
            &email,
            &Extras {
                preferences_url: Some("javascript:alert(1)"),
                ..Extras::default()
            },
        );
        assert!(!unsafe_url.html.contains("Manage email preferences"));
        assert!(!unsafe_url.text.contains("Manage email preferences"));
    }

    #[test]
    fn text_conversion_handles_links_tables_and_breaks() {
        assert_eq!(
            email_text(
                "<p>A\n   long   line</p><p><a href=\"mailto:a@b.co\">a@b.co</a> or <a href='https://x.test'>https://x.test</a></p>"
            ),
            "A long line\n\na@b.co or https://x.test"
        );
        assert_eq!(
            email_text(
                "<table><tr><th>Item</th><th>Qty</th><th>Amount</th></tr><tr><td>A &amp; B</td><td>2</td><td>₹4</td></tr></table>"
            ),
            "Item · Qty · Amount\nA & B · 2 · ₹4"
        );
        assert_eq!(
            email_text("<!--[if mso]><v:x href=\"y\"><![endif]--><p>One<br>two</p>"),
            "One\ntwo"
        );
    }
}

/// QF-4472: the audit's ReDoS inputs, at 64 KB, through every public entry
/// point of this module that runs a pattern, each under 50 ms.
#[cfg(test)]
mod redos_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn timed(name: &str, run: impl FnOnce()) {
        let started = Instant::now();
        run();
        let took = started.elapsed();
        assert!(took < Duration::from_millis(50), "{name} took {took:?}");
    }

    #[test]
    fn adversarial_64_kib_inputs_finish_quickly() {
        let n = 64 * 1024;
        let email = format!("a@{}<", ".".repeat(n));
        timed("is_valid_email", || assert!(!is_valid_email(&email)));
        let spaces = format!("x{}x", " ".repeat(n));
        timed("html_to_text spaces", || {
            html_to_text(&spaces);
        });
        let newlines = format!("x{}x", "\n ".repeat(n / 2));
        timed("html_to_text newlines", || {
            html_to_text(&newlines);
        });
        let open_tag = format!("<{}", "a".repeat(n));
        timed("sanitize_user_html", || {
            sanitize_user_html(&open_tag);
        });
        timed("sanitize_email_body", || {
            sanitize_email_body(&open_tag);
        });
        let attributes = format!("<a {}>", " onx=".repeat(n / 5));
        timed("sanitize_email_body attributes", || {
            sanitize_email_body(&attributes);
        });
        let links = format!("<a href=\"{}", "x".repeat(n));
        timed("email_text", || {
            email_text(&links);
        });
        let comment = format!("<!--{}", "-".repeat(n));
        timed("email_text comment", || {
            email_text(&comment);
        });
        let recipients = vec![format!("a@{}", "b.".repeat(n / 2))];
        timed("normalize_recipients", || {
            let _ = normalize_recipients(&recipients);
        });
    }

    #[test]
    fn rewritten_patterns_keep_their_meaning() {
        // The backreference rules: matching quotes only.
        assert_eq!(
            sanitize_user_html(r#"<a href="javascript:x">a</a><a href='javascript:y'>b</a>"#),
            "<a >a</a><a >b</a>"
        );
        assert_eq!(
            sanitize_user_html(r#"<a href="javascript:x'>a</a>"#),
            r#"<a href="javascript:x'>a</a>"#
        );
        // The lookahead rule: allowed images stay, other data URLs go.
        assert_eq!(
            sanitize_user_html(r#"<img src="data:image/png;base64,AAA"><img src='data:text/html,x'>"#),
            r#"<img src="data:image/png;base64,AAA"><img >"#
        );
        assert_eq!(
            sanitize_email_body(r#"<img src="DATA:image/svg+xml;base64,AA" onerror="x()">"#),
            "<img >"
        );
        assert_eq!(
            email_text(r#"<p><a href='https://w.dev/a'>Open</a></p>"#),
            "Open (https://w.dev/a)"
        );
    }
}
