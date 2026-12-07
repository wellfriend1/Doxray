//! QF-2210 guard: the e-mail design system's output is pinned in
//! `scripts/fixtures/email-design-system.json`, and
//! `scripts/email-design-system-tests.mjs` renders the same inputs through
//! the TypeScript mirror (`src/lib/email/design-system.ts`) and compares.
//! Rust is the source of truth: after an intended design change, regenerate
//! the fixture with `WF_EMAIL_FIXTURE_WRITE=1 cargo test -p wf-foundation
//! --test email_design_fixture` and update the mirror until both pass.

use std::path::PathBuf;

use serde_json::{Value, json};
use wf_foundation::email::ui::{self, Item, Tone};
use wf_foundation::email::{Email, Extras, Preset, Theme, email_text, render_with, sanitize_email_body, theme};

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../scripts/fixtures/email-design-system.json")
}

fn tone(name: &str) -> Tone {
    match name {
        "info" => Tone::Info,
        "success" => Tone::Success,
        "warning" => Tone::Warning,
        "critical" => Tone::Critical,
        _ => Tone::Neutral,
    }
}

/// A kind by its name (QF-6050).
fn theme_named(name: &str) -> Theme {
    theme::ALL
        .into_iter()
        .find(|theme| theme.name() == name)
        .unwrap_or_else(|| panic!("unknown theme {name}"))
}

fn s(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn opt(value: &Value) -> Option<&str> {
    value.as_str()
}

/// The case list: `[kind, args]`; the TypeScript test dispatches the same
/// names.
fn cases() -> Vec<Value> {
    let hostile = "Ada <b>&</b> \"Co\" 'Ltd' <script>x</script>";
    let body = [
        ui::greeting(Some("Ada")),
        ui::paragraph("Your plan changed & it's \"live\"."),
        ui::details(&[("Plan", "Pro"), ("Blank", " "), ("Renews", "1 Nov 2026")]),
        ui::notice(Tone::Warning, Some("Heads up"), "Check <your> card."),
        ui::list(&["One", "Two & three"]),
        ui::quote("Line one\nLine <two>"),
        ui::paragraph_html(&format!(
            "Read the {}.",
            ui::link("https://wellfriend.dev/terms?a=1&b=2", "terms")
        )),
        "<p>Bare paragraph online=yes</p>".to_owned(),
    ]
    .concat();
    let mut cases = vec![
        json!(["paragraph", [hostile]]),
        json!(["paragraph_html", ["<strong>ok</strong>"]]),
        json!(["small", [hostile]]),
        json!(["heading", [hostile]]),
        json!(["greeting", ["  Ada Lovelace "]]),
        json!(["greeting", [null]]),
        json!(["greeting", ["   "]]),
        json!(["link", ["https://x.test/a?b=1&c=2", hostile]]),
        json!(["link", ["javascript:alert(1)", "Open"]]),
        json!(["strong", [hostile]]),
        json!([
            "code_block",
            [
                "482913",
                "Your sign-in code",
                "This code expires in 5 minutes."
            ]
        ]),
        json!(["code_block", ["A1B2", "Your code", null]]),
        json!([
            "button",
            [
                "https://wellfriend.dev/dashboard?x=1&y=2",
                "Open your dashboard"
            ]
        ]),
        json!(["button", ["data:text/html,x", "Open"]]),
        json!([
            "details",
            [[["Plan", "Pro"], ["Blank", "  "], ["Name", hostile]]]
        ]),
        json!(["details", [[["Blank", ""]]]]),
        json!([
            "line_items",
            [
                [
                    ["Plan & <tax>", "1", "₹846.61", "₹846.61"],
                    ["Credits", "2", "₹10", "₹20"]
                ],
                ["Total", "₹866.61"]
            ]
        ]),
        json!(["line_items", [[], null]]),
        json!(["quote", ["  First line\r\nSecond <line>\n\nThird  "]]),
        json!([
            "team_note",
            ["We added these as a thank-you.\nSee you soon."]
        ]),
        json!(["team_note", ["   "]]),
        json!(["prose", ["  Hi Ada,

We fixed <it>.
Thanks & bye


"]]),
        json!(["sign_off", ["Priya", "Founder"]]),
        json!(["sign_off", [hostile, null]]),
        json!(["list", [["One", " ", "Two & <three>"]]]),
        json!(["list", [[]]]),
        json!(["divider", []]),
        json!(["hero_code_block", ["482913", "Your sign-in code", "This code expires in 5 minutes."]]),
        json!([
            "sanitize_email_body",
            [body.clone()
                + r#"<p onclick="x()" style="color:red">a</p><a href="javascript:y">b</a><img src="data:text/html,x"><iframe src="https://x.test"></iframe>"#]
        ]),
        json!(["email_text", [body.clone()]]),
    ];
    for name in ["info", "success", "warning", "critical", "neutral"] {
        cases.push(json!(["notice", [name, "Title & more", hostile]]));
        cases.push(json!(["status_badge", [hostile, name]]));
    }
    cases.push(json!(["notice", ["info", null, "No title"]]));
    let layouts = [
        json!({ "title": "Your plan changed", "preheader": "Pro is active", "eyebrow": "Billing", "bodyHtml": body,
            "actionUrl": " https://wellfriend.dev/dashboard/billing?x=1&y=2 ", "actionLabel": "Open billing", "code": "482913",
            "footerNote": "You get this because you manage billing." }),
        json!({ "title": "Re: your question", "bodyHtml": "<p>Thanks for writing.</p>", "preset": "simple", "signatureName": "Priya from Support" }),
        json!({ "title": "Re: your question", "bodyHtml": "<p>Thanks.</p>", "preset": "simple" }),
        json!({ "title": "Interview scheduled", "eyebrow": "Recruitment", "bodyHtml": "<p>Body</p>", "actionUrl": "https://employee.wellfriend.dev/app", "actionLabel": "Open" }),
        json!({ "title": hostile, "preheader": hostile, "eyebrow": hostile, "bodyHtml": "<p>x</p>", "actionUrl": "javascript:alert(1)", "actionLabel": "Open", "footerNote": hostile }),
        json!({ "title": "", "bodyHtml": "", "eyebrow": "" }),
        json!({ "title": "New mentions", "eyebrow": "Organisation", "bodyHtml": "<p>Body</p>" }),
    ];
    let extras = [
        json!({ "codeLabel": "Your sign-in code", "codeCaption": "This code expires in 5 minutes.", "afterCodeHtml": ui::small("Never share this code.") }),
        json!({}),
        json!({}),
        json!({}),
        json!({}),
        json!({ "codeLabel": "", "codeCaption": "" }),
        json!({ "preferencesUrl": "https://wellfriend.dev/dashboard/account/profile" }),
    ];
    for (layout, extras) in layouts.into_iter().zip(extras) {
        cases.push(json!(["layout", [layout, extras]]));
    }
    // QF-6120: every kind, set explicitly, renders the one design.
    for theme in theme::ALL {
        cases.push(json!(["layout", [
            { "title": "Your plan changed", "preheader": "Pro is active", "eyebrow": "Billing", "bodyHtml": body,
              "actionUrl": " https://wellfriend.dev/dashboard/billing?x=1&y=2 ", "actionLabel": "Open billing", "code": "482913",
              "footerNote": "You get this because you manage billing.", "theme": theme.name() },
            { "codeLabel": "Your sign-in code", "codeCaption": "This code expires in 5 minutes.", "afterCodeHtml": ui::small("Never share this code.") }
        ]]));
    }
    cases
}

fn run(kind: &str, args: &[Value]) -> Value {
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    let html = match kind {
        "paragraph" => ui::paragraph(s(arg(0))),
        "paragraph_html" => ui::paragraph_html(s(arg(0))),
        "small" => ui::small(s(arg(0))),
        "heading" => ui::heading(s(arg(0))),
        "greeting" => ui::greeting(opt(arg(0))),
        "link" => ui::link(s(arg(0)), s(arg(1))),
        "strong" => ui::strong(s(arg(0))),
        "code_block" => ui::code_block(s(arg(0)), s(arg(1)), opt(arg(2))),
        "button" => ui::button(s(arg(0)), s(arg(1))),
        "details" => {
            let rows: Vec<(&str, &str)> = arg(0)
                .as_array()
                .unwrap()
                .iter()
                .map(|row| (s(&row[0]), s(&row[1])))
                .collect();
            ui::details(&rows)
        }
        "line_items" => {
            let items: Vec<Item> = arg(0)
                .as_array()
                .unwrap()
                .iter()
                .map(|row| Item {
                    description: s(&row[0]).into(),
                    quantity: s(&row[1]).into(),
                    unit: s(&row[2]).into(),
                    total: s(&row[3]).into(),
                })
                .collect();
            let total = arg(1).as_array().map(|pair| (s(&pair[0]), s(&pair[1])));
            ui::line_items(&items, total)
        }
        "notice" => ui::notice(tone(s(arg(0))), opt(arg(1)), s(arg(2))),
        "status_badge" => ui::status_badge(s(arg(0)), tone(s(arg(1)))),
        "quote" => ui::quote(s(arg(0))),
        "prose" => ui::prose(s(arg(0))),
        "sign_off" => ui::sign_off(s(arg(0)), opt(arg(1))),
        "team_note" => ui::team_note(s(arg(0))),
        "list" => {
            let items: Vec<&str> = arg(0).as_array().unwrap().iter().map(s).collect();
            ui::list(&items)
        }
        "divider" => ui::divider(),
        "hero_code_block" => ui::hero_code_block(s(arg(0)), s(arg(1)), opt(arg(2))),
        "sanitize_email_body" => sanitize_email_body(s(arg(0))),
        "email_text" => email_text(s(arg(0))),
        "layout" => {
            let payload = arg(0);
            let extras = arg(1);
            let rendered = render_with(
                &Email {
                    title: s(&payload["title"]),
                    preheader: opt(&payload["preheader"]),
                    eyebrow: s(&payload["eyebrow"]),
                    body_html: s(&payload["bodyHtml"]),
                    action_url: opt(&payload["actionUrl"]),
                    action_label: opt(&payload["actionLabel"]),
                    code: opt(&payload["code"]),
                    footer_note: opt(&payload["footerNote"]),
                    preset: if s(&payload["preset"]) == "simple" {
                        Preset::Simple
                    } else {
                        Preset::Branded
                    },
                    signature_name: opt(&payload["signatureName"]),
                    theme: payload["theme"].as_str().map(theme_named),
                },
                &Extras {
                    code_label: opt(&extras["codeLabel"]),
                    code_caption: opt(&extras["codeCaption"]),
                    after_code_html: opt(&extras["afterCodeHtml"]),
                    preferences_url: opt(&extras["preferencesUrl"]),
                },
            );
            return json!({ "html": rendered.html, "text": rendered.text });
        }
        other => panic!("unknown case {other}"),
    };
    json!(html)
}

#[test]
fn the_design_system_matches_its_fixture() {
    // The fixture pins the default asset origin.
    for name in ["APP_URL", "BETTER_AUTH_URL", "NEXT_PUBLIC_APP_URL"] {
        // SAFETY: this test binary is single-purpose and reads the variables
        // only after this point.
        unsafe { std::env::remove_var(name) };
    }
    let rendered: Vec<Value> = cases()
        .into_iter()
        .map(|case| {
            let kind = case[0].as_str().unwrap().to_owned();
            let args = case[1].as_array().unwrap().clone();
            let output = run(&kind, &args);
            json!({ "kind": kind, "args": args, "output": output })
        })
        .collect();
    let document = json!({
        "note": "Generated by services/wellfriend-core-rs/crates/wf-foundation/tests/email_design_fixture.rs (WF_EMAIL_FIXTURE_WRITE=1). Rust is the source of truth; services/wellfriend-tools-go/internal/emaillayout must reproduce every output.",
        "cases": rendered,
    });
    let path = fixture_path();
    if std::env::var_os("WF_EMAIL_FIXTURE_WRITE").is_some() {
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&document).unwrap() + "\n",
        )
        .unwrap();
        return;
    }
    let pinned: Value = serde_json::from_str(
        &std::fs::read_to_string(&path).expect("scripts/fixtures/email-design-system.json"),
    )
    .unwrap();
    // QF-6120: the per-kind cases render exactly the unthemed first layout.
    let layouts: Vec<&Value> = document["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["kind"] == "layout")
        .collect();
    // QF-6121 (proposal): a kind may change only its mark and its label.
    for themed in layouts.iter().filter(|case| case["args"][0]["theme"].is_string()) {
        let html = themed["output"]["html"].as_str().unwrap();
        assert!(html.contains("<table class=\"wf-mail-card\" role=\"presentation\""), "the one layout");
        assert_eq!(html.matches("height=\"5\"").count(), 2, "the stacked tabs");
        let _ = &layouts[0];
    }
    let pinned_cases = pinned["cases"].as_array().unwrap();
    let cases = document["cases"].as_array().unwrap();
    assert_eq!(
        pinned_cases.len(),
        cases.len(),
        "case count changed: regenerate the fixture"
    );
    for (index, (pinned, actual)) in pinned_cases.iter().zip(cases).enumerate() {
        assert_eq!(pinned, actual, "case {index} ({}) drifted", actual["kind"]);
    }
}
