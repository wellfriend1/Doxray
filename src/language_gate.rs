//! Pre-flight Unicode script & language gate (<10 ms).
//! Prevents wasting OCR/AI calls guessing on non-Latin or ambiguous scripts
//! when the user omitted explicit `ocr_languages`.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::Workspace;
use crate::store::Result;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Script {
    Latin,
    Arabic,
    Devanagari,
    Cjk,
    Cyrillic,
    Hangul,
    Thai,
    Hebrew,
    Greek,
    Bengali,
    Tamil,
    Other,
}

impl Script {
    fn label(self) -> &'static str {
        match self {
            Self::Latin => "latin",
            Self::Arabic => "arabic",
            Self::Devanagari => "devanagari",
            Self::Cjk => "cjk",
            Self::Cyrillic => "cyrillic",
            Self::Hangul => "hangul",
            Self::Thai => "thai",
            Self::Hebrew => "hebrew",
            Self::Greek => "greek",
            Self::Bengali => "bengali",
            Self::Tamil => "tamil",
            Self::Other => "other",
        }
    }

    fn suggested_packs(self) -> &'static [&'static str] {
        match self {
            Self::Latin => &["eng"],
            Self::Arabic => &["ara", "fas", "urd"],
            Self::Devanagari => &["hin", "mar", "nep"],
            Self::Cjk => &["chi_sim", "chi_tra", "jpn"],
            Self::Cyrillic => &["rus", "ukr", "bul"],
            Self::Hangul => &["kor"],
            Self::Thai => &["tha"],
            Self::Hebrew => &["heb"],
            Self::Greek => &["ell"],
            Self::Bengali => &["ben"],
            Self::Tamil => &["tam"],
            Self::Other => &["eng"],
        }
    }
}

fn classify_char(ch: char) -> Option<Script> {
    if !ch.is_alphabetic() {
        return None;
    }
    let cp = ch as u32;
    let script = match cp {
        0x0041..=0x024F | 0x1E00..=0x1EFF => Script::Latin,
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF => Script::Arabic,
        0x0900..=0x097F => Script::Devanagari,
        0x4E00..=0x9FFF | 0x3040..=0x30FF | 0x3400..=0x4DBF => Script::Cjk,
        0x0400..=0x04FF | 0x0500..=0x052F => Script::Cyrillic,
        0xAC00..=0xD7AF | 0x1100..=0x11FF => Script::Hangul,
        0x0E00..=0x0E7F => Script::Thai,
        0x0590..=0x05FF => Script::Hebrew,
        0x0370..=0x03FF => Script::Greek,
        0x0980..=0x09FF => Script::Bengali,
        0x0B80..=0x0BFF => Script::Tamil,
        _ => Script::Other,
    };
    Some(script)
}

/// Evaluate whether processing can proceed immediately or must pause and ask
/// the user to select `ocr_languages`.
pub fn check_text(explicit_languages: Option<&[String]>, sample_text: &str) -> Value {
    if let Some(langs) = explicit_languages {
        if !langs.is_empty() {
            return json!({
                "status": "ready",
                "reason": "explicit_user_languages",
                "languages": langs,
                "detected_scripts": [],
                "suggested_languages": langs,
            });
        }
    }
    let mut counts: BTreeMap<Script, usize> = BTreeMap::new();
    let mut total = 0usize;
    for ch in sample_text.chars().take(16_384) {
        if let Some(script) = classify_char(ch) {
            *counts.entry(script).or_insert(0) += 1;
            total += 1;
        }
    }
    if total < 12 {
        return json!({
            "status": "ready",
            "reason": "insufficient_text_for_script_rejection",
            "languages": ["eng"],
            "detected_scripts": [],
            "suggested_languages": ["eng"],
        });
    }
    let latin = *counts.get(&Script::Latin).unwrap_or(&0);
    let latin_ratio = latin as f64 / total as f64;
    let mut ranked: Vec<(Script, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1));
    let detected: Vec<Value> = ranked
        .iter()
        .map(|(script, count)| {
            json!({
                "script": script.label(),
                "chars": count,
                "ratio": (*count as f64 / total as f64 * 1000.0).round() / 1000.0,
            })
        })
        .collect();
    if latin_ratio >= 0.90 {
        return json!({
            "status": "ready",
            "reason": "high_confidence_latin",
            "languages": ["eng"],
            "detected_scripts": detected,
            "suggested_languages": ["eng"],
        });
    }
    let mut suggested = Vec::new();
    for (script, count) in &ranked {
        if (*count as f64 / total as f64) >= 0.08 {
            for &pack in script.suggested_packs() {
                if !suggested.contains(&pack) {
                    suggested.push(pack);
                }
            }
        }
    }
    if suggested.is_empty() {
        suggested.push("eng");
    }
    json!({
        "status": "language_selection_required",
        "reason": "non_latin_or_mixed_script_detected",
        "languages": [],
        "detected_scripts": detected,
        "suggested_languages": suggested,
        "message": "Document contains non-Latin or mixed script and no ocr_languages were specified. Select language pack(s) before OCR/AI processing.",
    })
}

/// Inspect workspace native evidence for an occurrence (or explicit sample text)
/// before running OCR/AI.
pub fn check_workspace(
    workspace: &Workspace,
    explicit_languages: Option<&[String]>,
    occurrence: Option<u64>,
    sample_text: Option<&str>,
) -> Result<Value> {
    if let Some(text) = sample_text {
        return Ok(check_text(explicit_languages, text));
    }
    let mut combined = String::new();
    let rev_dir = workspace.root().join("revisions");
    if rev_dir.is_dir() {
        let mut revisions: Vec<_> = std::fs::read_dir(&rev_dir)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        revisions.sort();
        if let Some(latest) = revisions.last() {
            let ev_path = latest.join("evidence.json");
            if ev_path.is_file() {
                if let Ok(blocks) = serde_json::from_slice::<Vec<Value>>(&std::fs::read(&ev_path)?) {
                    for blk in blocks {
                        if let Some(target_occ) = occurrence {
                            if blk.get("occurrence").and_then(Value::as_u64) != Some(target_occ) {
                                continue;
                            }
                        }
                        if let Some(text) = blk.get("text").and_then(Value::as_str) {
                            combined.push_str(text);
                            combined.push(' ');
                            if combined.len() >= 16_384 {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(check_text(explicit_languages, &combined))
}
