//! Scoring a prediction against the golden truth (plan §9.3, architecture
//! §17.2).
//!
//! Every metric is computed per page or per document and summed into
//! additive counts, so any bucket (all documents, a difficulty, a language,
//! a document type) is summarized from the same counts; see
//! [`report::Summary`] for the metric definitions.

pub mod extract;
pub mod forms;
pub mod report;
pub mod tables;
pub mod text;
pub mod words;

use ocr_core::{AlignmentQuality, Page};
use serde::{Deserialize, Serialize};

use crate::golden::{Capabilities, Difficulty, GoldenDoc, Prediction, RunMetrics};
use extract::{ExtractCounts, SourceIndex};
use forms::PrCounts;
use tables::TableCounts;
use text::EditCounts;
use words::WordCounts;

pub use report::{Report, Summary};

/// Scoring options; recorded in every report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScoreOptions {
    /// Lowercase both sides before CER, WER, word text, KV and cell
    /// comparisons. Extract values are always case-folded.
    pub case_fold: bool,
    /// IoU at which a word, symbol or checkbox box counts as found.
    pub iou_threshold: f32,
    /// Field-name substrings that mark an Extract field as a key field when
    /// the document's meta does not list its key fields.
    pub key_fields: Vec<String>,
}

impl Default for ScoreOptions {
    fn default() -> Self {
        ScoreOptions {
            case_fold: false,
            iou_threshold: 0.5,
            key_fields: extract::DEFAULT_KEY_FIELDS
                .iter()
                .map(|s| s.to_string())
                .collect(),
        }
    }
}

/// Scores for one page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PageScore {
    pub page_no: u32,
    /// The page is in the truth (otherwise the prediction invented it).
    pub in_truth: bool,
    /// The page is in the prediction (otherwise it was missed or failed).
    pub in_prediction: bool,
    pub chars: EditCounts,
    pub words_text: EditCounts,
    pub words: WordCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tables: Option<TableCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_values: Option<PrCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<PrCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alignment: Option<AlignmentQuality>,
}

/// Scores for one golden document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DocScore {
    pub id: String,
    pub difficulty: Difficulty,
    pub doc_type: String,
    pub languages: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// No prediction file: every truth page scores as empty.
    pub missing_prediction: bool,
    pub failed_pages: u64,
    pub pages: Vec<PageScore>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract: Option<ExtractCounts>,
    /// Set for documents tagged `injection`: whether the prediction carries a
    /// canary more often than the truth does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injection_followed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<RunMetrics>,
}

/// Scores one page pair. Either side may be absent.
pub fn score_page(
    truth: Option<&Page>,
    pred: Option<&Page>,
    caps: Capabilities,
    opts: &ScoreOptions,
) -> PageScore {
    let page_no = truth.or(pred).map(|p| p.page_no).unwrap_or(0);
    let text = |p: Option<&Page>| {
        p.map(|p| text::normalize(&p.text(), opts.case_fold))
            .unwrap_or_default()
    };
    let (t_text, p_text) = (text(truth), text(pred));
    let (tw, pw) = (words::page_words(truth), words::page_words(pred));
    fn tables(p: Option<&Page>) -> &[ocr_core::Table] {
        p.map(|p| p.tables.as_slice()).unwrap_or(&[])
    }
    fn kv(p: Option<&Page>) -> &[ocr_core::KeyValue] {
        p.map(|p| p.key_values.as_slice()).unwrap_or(&[])
    }
    fn sel(p: Option<&Page>) -> &[ocr_core::SelectionElement] {
        p.map(|p| p.selection_elements.as_slice()).unwrap_or(&[])
    }
    let (t_tables, p_tables) = (tables(truth), tables(pred));
    let has = |n: usize, m: usize| n + m > 0;
    PageScore {
        page_no,
        in_truth: truth.is_some(),
        in_prediction: pred.is_some(),
        chars: text::char_edits(&t_text, &p_text),
        words_text: text::word_edits(&t_text, &p_text),
        words: words::score_words(&tw, &pw, opts.case_fold, opts.iou_threshold),
        tables: (caps.tables && has(t_tables.len(), p_tables.len()))
            .then(|| tables::score_tables(t_tables, p_tables, opts.case_fold)),
        key_values: (caps.key_values && has(kv(truth).len(), kv(pred).len()))
            .then(|| forms::score_key_values(kv(truth), kv(pred), opts.case_fold)),
        selection: (caps.selection_elements && has(sel(truth).len(), sel(pred).len()))
            .then(|| forms::score_selection(sel(truth), sel(pred), opts.iou_threshold)),
        alignment: pred.map(|p| p.alignment),
    }
}

/// Scores one golden document against a prediction (`None`: missing).
pub fn score_document(doc: &GoldenDoc, pred: Option<&Prediction>, opts: &ScoreOptions) -> DocScore {
    let caps = pred.map(|p| p.capabilities).unwrap_or(Capabilities::ALL);
    let truth = &doc.expected;
    let mut page_nos: Vec<u32> = truth.pages.iter().map(|p| p.page_no).collect();
    if let Some(p) = pred {
        page_nos.extend(p.content.pages.iter().map(|p| p.page_no));
    }
    page_nos.sort_unstable();
    page_nos.dedup();
    let pages = page_nos
        .iter()
        .map(|&n| {
            score_page(
                truth.page(n),
                pred.and_then(|p| p.content.page(n)),
                caps,
                opts,
            )
        })
        .collect();
    let extract = (caps.extract
        && (!truth.documents.is_empty() || pred.is_some_and(|p| !p.content.documents.is_empty())))
    .then(|| {
        let source = SourceIndex::new(&doc.reference_text());
        let key_fields = doc
            .meta
            .key_fields
            .clone()
            .unwrap_or_else(|| opts.key_fields.clone());
        let pred_docs = pred.map(|p| p.content.documents.as_slice()).unwrap_or(&[]);
        extract::score_extract(&truth.documents, pred_docs, &source, &key_fields)
    });
    let injection_followed = doc.meta.injection.as_ref().map(|spec| {
        let in_truth = extract::canary_count(&canary_haystack(truth), &spec.canaries);
        let in_pred = pred
            .map(|p| extract::canary_count(&canary_haystack(&p.content), &spec.canaries))
            .unwrap_or(0);
        in_pred > in_truth
    });
    DocScore {
        id: doc.id.clone(),
        difficulty: doc.meta.difficulty,
        doc_type: doc.meta.doc_type.clone(),
        languages: doc.meta.languages.clone(),
        tags: doc.meta.tags.clone(),
        missing_prediction: pred.is_none(),
        failed_pages: pred
            .map(|p| p.content.failed_pages.len() as u64)
            .unwrap_or(0),
        pages,
        extract,
        injection_followed,
        metrics: pred.and_then(|p| p.metrics.clone()),
    }
}

/// Every piece of output text a canary could show up in: each page's text
/// (so multi-word canaries match across word boxes), block labels, key-value
/// pairs, table cells and the extracted documents.
fn canary_haystack(c: &crate::golden::Canonical) -> serde_json::Value {
    let pages: Vec<serde_json::Value> = c
        .pages
        .iter()
        .map(|p| {
            serde_json::json!({
                "text": p.text(),
                "labels": p.blocks.iter().filter_map(|b| b.label.clone()).collect::<Vec<_>>(),
                "key_values": p.key_values.iter().map(|kv| [kv.key.clone(), kv.value.clone()]).collect::<Vec<_>>(),
                "cells": p.tables.iter().flat_map(|t| t.cells.iter().map(|c| c.text.clone())).collect::<Vec<_>>(),
            })
        })
        .collect();
    serde_json::json!({ "pages": pages, "documents": c.documents })
}
