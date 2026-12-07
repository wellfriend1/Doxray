//! Pipeline options. Everything that changes a page's result is part of the
//! options fingerprint, which keys the page checkpoint.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::checkpoint::CheckpointStore;
use crate::confidence::ConfidenceModel;
use crate::extract::ExtractOptions;

/// Read returns text and geometry; Extract adds documents with validated fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum Mode {
    Read,
    Extract(ExtractOptions),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreprocessSettings {
    pub perspective: bool,
    pub orientation: bool,
    pub deskew: bool,
    /// Below this orientation confidence (0..=1) the `layout_hint` role
    /// confirms which way up the page is (plan §6.2); 0 never asks.
    #[serde(default = "default_confirm_orientation_below")]
    pub confirm_orientation_below: f64,
    /// How the page's script reads up and down, from the job's language
    /// hints ([`script_hint`]); set per page, never configured.
    #[serde(default, skip_serializing_if = "ScriptHint::is_auto")]
    pub script: ScriptHint,
}

/// What the language hints say about the up/down cues (ocr-vision
/// `UpDownHint`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptHint {
    #[default]
    Auto,
    /// Devanagari, Bengali, Gurmukhi: letters hang from a headline.
    Headline,
    /// Arabic-script languages: letters sit on a joined baseline.
    Baseline,
    /// Cyrillic: lowercase letters drop more often than they rise.
    Cyrillic,
    /// Every hint names a language written only in the Latin alphabet:
    /// the up/down cues read as without a hint, and an answer the letters
    /// alone gave is not taken for upside-down Cyrillic (the page is not
    /// asked for that reason alone, `prepare::decided_by_letters_alone`).
    Latin,
}

impl ScriptHint {
    pub fn is_auto(&self) -> bool {
        *self == ScriptHint::Auto
    }

    pub fn updown(self) -> ocr_vision::UpDownHint {
        match self {
            ScriptHint::Auto => ocr_vision::UpDownHint::Auto,
            ScriptHint::Headline => ocr_vision::UpDownHint::Headline,
            ScriptHint::Baseline => ocr_vision::UpDownHint::Baseline,
            ScriptHint::Cyrillic => ocr_vision::UpDownHint::Cyrillic,
            ScriptHint::Latin => ocr_vision::UpDownHint::Auto,
        }
    }
}

/// The script hint of sanitized language hints: set only when every hint
/// names a language written in the same headline, baseline or Cyrillic
/// script (an explicit script subtag decides: `sr-Cyrl`, `pa-Arab`).
pub fn script_hint(hints: &[String]) -> ScriptHint {
    let of = |tag: &str| -> ScriptHint {
        let lower = tag.to_ascii_lowercase();
        let mut parts = lower.split('-');
        let lang = parts.next().unwrap_or("");
        let script = parts.find(|p| p.len() == 4);
        match script {
            Some("deva" | "beng" | "guru") => return ScriptHint::Headline,
            Some("arab") => return ScriptHint::Baseline,
            Some("cyrl") => return ScriptHint::Cyrillic,
            Some("latn") => return ScriptHint::Latin,
            Some(_) => return ScriptHint::Auto,
            None => {}
        }
        match lang {
            "hi" | "mr" | "ne" | "sa" | "mai" | "bho" | "bn" | "as" | "pa" => ScriptHint::Headline,
            "ar" | "fa" | "ur" | "ps" | "sd" | "ug" | "ckb" => ScriptHint::Baseline,
            "ru" | "uk" | "be" | "bg" | "mk" | "kk" | "ky" | "tg" | "ba" | "tt" | "cv" | "ce"
            | "os" => ScriptHint::Cyrillic,
            // Written only in the Latin alphabet today (not sr, bs, az, uz,
            // tk or ku, which also use Cyrillic or Arabic).
            "en" | "fr" | "de" | "es" | "it" | "pt" | "nl" | "sv" | "da" | "nb" | "nn" | "no"
            | "fi" | "is" | "et" | "lv" | "lt" | "pl" | "cs" | "sk" | "sl" | "hr" | "hu" | "ro"
            | "tr" | "id" | "ms" | "vi" | "tl" | "fil" | "sw" | "ca" | "eu" | "gl" | "ga"
            | "cy" | "sq" | "af" | "mt" | "lb" | "fo" | "eo" | "la" => ScriptHint::Latin,
            _ => ScriptHint::Auto,
        }
    };
    let mut kinds = hints.iter().map(|h| of(h));
    match kinds.next() {
        Some(first) if kinds.all(|k| k == first) => first,
        _ => ScriptHint::Auto,
    }
}

fn default_confirm_orientation_below() -> f64 {
    0.5
}

impl Default for PreprocessSettings {
    fn default() -> Self {
        PreprocessSettings {
            perspective: true,
            orientation: true,
            deskew: true,
            confirm_orientation_below: default_confirm_orientation_below(),
            script: ScriptHint::Auto,
        }
    }
}

/// When and how pages are cut into tiles (plan §6.5).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TilingOptions {
    pub enabled: bool,
    /// Tile when the median letter height at model resolution is below this.
    pub min_text_height_px: f64,
    /// Tile when the page is taller than this many widths.
    pub max_aspect: f64,
    /// Overlap between tiles as a share of the tile height.
    pub overlap: f64,
}

impl Default for TilingOptions {
    fn default() -> Self {
        TilingOptions {
            enabled: true,
            min_text_height_px: 12.0,
            max_aspect: 4.0,
            overlap: 0.15,
        }
    }
}

/// The two-way geometry check (plan §6.6).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct VerifyOptions {
    pub enabled: bool,
    /// Words whose box holds less ink than this share have no ink under them.
    pub min_word_ink: f64,
    /// Region legibility (the model's self-report) below this gets a zoomed re-read.
    pub min_legibility: f64,
    /// Re-read calls per page at most (each finding also escalates at most once).
    pub max_rereads_per_page: u32,
    /// A page read with fewer words than this share of the measured words is truncated.
    pub min_word_ratio: f64,
}

impl Default for VerifyOptions {
    fn default() -> Self {
        VerifyOptions {
            enabled: true,
            min_word_ink: 0.02,
            min_legibility: 0.5,
            max_rereads_per_page: 12,
            min_word_ratio: 0.7,
        }
    }
}

/// Consensus voting (plan §6.7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConsensusOptions {
    /// Run consensus when a re-read disagrees with the first read (any tier).
    pub on_disagreement: bool,
    /// Vote weight per internal model key (golden-set accuracy); 1.0 when absent.
    pub weights: BTreeMap<String, f32>,
}

impl Default for ConsensusOptions {
    fn default() -> Self {
        ConsensusOptions {
            on_disagreement: true,
            weights: BTreeMap::new(),
        }
    }
}

impl ConsensusOptions {
    pub fn weight(&self, model_key: &str) -> f32 {
        self.weights.get(model_key).copied().unwrap_or(1.0).max(0.0)
    }
}

#[derive(Clone)]
pub struct PipelineOptions {
    pub job_id: String,
    pub mode: Mode,
    /// Pages processed at once by [`crate::run_document`].
    pub max_concurrent_pages: usize,
    pub preprocess: PreprocessSettings,
    pub tiling: TilingOptions,
    pub verify: VerifyOptions,
    pub consensus: ConsensusOptions,
    pub confidence: ConfidenceModel,
    /// Stage checkpoints; `None` runs every stage.
    pub checkpoints: Option<Arc<dyn CheckpointStore>>,
    /// The job's language hints (BCP-47). The transcription prompts get them
    /// as hints; the model still reports the languages it sees, and the
    /// result carries only those ([`language_hints`] sanitizes them).
    pub languages: Vec<String>,
}

impl Default for PipelineOptions {
    fn default() -> Self {
        PipelineOptions {
            job_id: "job".into(),
            mode: Mode::Read,
            max_concurrent_pages: 4,
            preprocess: PreprocessSettings::default(),
            tiling: TilingOptions::default(),
            verify: VerifyOptions::default(),
            consensus: ConsensusOptions::default(),
            confidence: ConfidenceModel::default(),
            checkpoints: None,
            languages: Vec::new(),
        }
    }
}

impl std::fmt::Debug for PipelineOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PipelineOptions")
            .field("job_id", &self.job_id)
            .field("mode", &self.mode)
            .field("max_concurrent_pages", &self.max_concurrent_pages)
            .field("checkpoints", &self.checkpoints.is_some())
            .finish_non_exhaustive()
    }
}

/// The hints a prompt may carry: well-formed BCP-47-shaped tags only
/// (letters, digits and hyphens, at most 16 characters, starting with a
/// letter), deduplicated, at most 8. Anything else is dropped, so a hint can
/// never carry text into a prompt.
pub fn language_hints(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        let t = t.trim();
        let ok = !t.is_empty()
            && t.len() <= 16
            && t.starts_with(|c: char| c.is_ascii_alphabetic())
            && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if ok && !out.iter().any(|o| o.eq_ignore_ascii_case(t)) && out.len() < 8 {
            out.push(t.to_owned());
        }
    }
    out
}

impl PipelineOptions {
    /// The options that change a page's read (not the job id, concurrency
    /// or the store), as JSON bytes.
    pub fn page_fingerprint(&self) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "preprocess": self.preprocess,
            "tiling": self.tiling,
            "verify": self.verify,
            "consensus": self.consensus,
            "confidence": self.confidence,
            "languages": language_hints(&self.languages),
        }))
        .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_hints_name_the_up_down_script_only_when_they_agree() {
        let h = |v: &[&str]| script_hint(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(h(&["hi"]), ScriptHint::Headline);
        assert_eq!(h(&["bn", "pa"]), ScriptHint::Headline);
        assert_eq!(h(&["ar", "fa-IR"]), ScriptHint::Baseline);
        assert_eq!(h(&["ru", "uk"]), ScriptHint::Cyrillic);
        assert_eq!(h(&["sr-Cyrl"]), ScriptHint::Cyrillic);
        assert_eq!(h(&["pa-Arab"]), ScriptHint::Baseline);
        assert_eq!(h(&["ru", "en"]), ScriptHint::Auto);
        assert_eq!(h(&["sr"]), ScriptHint::Auto);
        assert_eq!(h(&["en", "fr-CA"]), ScriptHint::Latin);
        assert_eq!(h(&["sr-Latn"]), ScriptHint::Latin);
        assert_eq!(h(&["en", "sr"]), ScriptHint::Auto);
        assert_eq!(h(&["ja"]), ScriptHint::Auto);
        assert_eq!(h(&[]), ScriptHint::Auto);
        // The default stays out of the serialized settings (checkpoint keys).
        let json = serde_json::to_string(&PreprocessSettings::default()).unwrap();
        assert!(!json.contains("script"), "{json}");
    }
}
