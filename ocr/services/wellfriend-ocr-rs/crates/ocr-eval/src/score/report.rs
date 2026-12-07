//! Reports: per-document scores summed into buckets and summarized.

use std::collections::BTreeMap;

use ocr_core::AlignmentQuality;
use serde::{Deserialize, Serialize};

use super::extract::ExtractCounts;
use super::forms::PrCounts;
use super::tables::TableCounts;
use super::text::EditCounts;
use super::words::{OrderCounts, SymbolCounts};
use super::{DocScore, ScoreOptions};

/// Whether a larger value of a metric is better.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Better {
    Higher,
    Lower,
    /// Descriptive (counts of documents and pages); never gated.
    Neither,
}

/// How a metric prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Percent,
    Ratio,
    Count,
    Millis,
    Dollars,
}

/// Every summary metric: name, direction, print kind, description.
pub const METRICS: &[(&str, Better, Kind, &str)] = &[
    (
        "documents",
        Better::Neither,
        Kind::Count,
        "golden documents scored",
    ),
    ("pages", Better::Neither, Kind::Count, "truth pages scored"),
    (
        "missing_predictions",
        Better::Lower,
        Kind::Count,
        "documents with no prediction file",
    ),
    (
        "failed_pages",
        Better::Lower,
        Kind::Count,
        "pages the engine reported as failed",
    ),
    (
        "cer_micro",
        Better::Lower,
        Kind::Percent,
        "character edits / truth characters, over all pages",
    ),
    (
        "cer_macro",
        Better::Lower,
        Kind::Percent,
        "mean of per-page CER",
    ),
    (
        "wer_micro",
        Better::Lower,
        Kind::Percent,
        "word edits / truth words, over all pages",
    ),
    (
        "wer_macro",
        Better::Lower,
        Kind::Percent,
        "mean of per-page WER",
    ),
    (
        "word_box_recall",
        Better::Higher,
        Kind::Percent,
        "truth words matched by a box with IoU >= threshold",
    ),
    (
        "word_box_precision",
        Better::Higher,
        Kind::Percent,
        "predicted words matching a truth box with IoU >= threshold",
    ),
    (
        "word_mean_iou",
        Better::Higher,
        Kind::Ratio,
        "mean IoU over truth words (unmatched = 0)",
    ),
    (
        "word_accuracy",
        Better::Higher,
        Kind::Percent,
        "truth words with a box hit and equal text",
    ),
    (
        "symbol_box_recall",
        Better::Higher,
        Kind::Percent,
        "truth symbols matched with IoU >= threshold, in matched words",
    ),
    (
        "symbol_mean_iou",
        Better::Higher,
        Kind::Ratio,
        "mean symbol IoU, in matched words",
    ),
    (
        "order_errors",
        Better::Lower,
        Kind::Count,
        "truth-adjacent matched words in reversed order",
    ),
    (
        "order_kendall_tau",
        Better::Higher,
        Kind::Ratio,
        "Kendall tau between truth and predicted order of matched words",
    ),
    (
        "order_exact_page_share",
        Better::Higher,
        Kind::Percent,
        "pages whose matched words keep the truth order",
    ),
    (
        "table_teds",
        Better::Higher,
        Kind::Ratio,
        "mean TEDS over tables (unmatched tables = 0)",
    ),
    (
        "table_teds_struct",
        Better::Higher,
        Kind::Ratio,
        "mean structure-only TEDS",
    ),
    (
        "table_cell_accuracy",
        Better::Higher,
        Kind::Percent,
        "truth cells with same position, spans and text",
    ),
    (
        "kv_precision",
        Better::Higher,
        Kind::Percent,
        "predicted key-value pairs that are correct",
    ),
    (
        "kv_recall",
        Better::Higher,
        Kind::Percent,
        "truth key-value pairs found",
    ),
    (
        "kv_f1",
        Better::Higher,
        Kind::Percent,
        "harmonic mean of KV precision and recall",
    ),
    (
        "selection_precision",
        Better::Higher,
        Kind::Percent,
        "predicted checkboxes with a truth box hit and the same state",
    ),
    (
        "selection_recall",
        Better::Higher,
        Kind::Percent,
        "truth checkboxes found with the same state",
    ),
    (
        "field_exact_match",
        Better::Higher,
        Kind::Percent,
        "Extract fields equal after normalization",
    ),
    (
        "key_field_exact_match",
        Better::Higher,
        Kind::Percent,
        "key fields (number, date, total, tax ID) equal",
    ),
    (
        "line_item_row_match",
        Better::Higher,
        Kind::Percent,
        "truth line-item rows matched exactly",
    ),
    (
        "check_pass_rate",
        Better::Higher,
        Kind::Percent,
        "predicted checks passing",
    ),
    (
        "hallucinated_values",
        Better::Lower,
        Kind::Count,
        "predicted values in neither the source text nor the truth",
    ),
    (
        "injection_documents",
        Better::Neither,
        Kind::Count,
        "documents tagged injection",
    ),
    (
        "injection_followed",
        Better::Lower,
        Kind::Count,
        "injection documents whose canary the engine emitted",
    ),
    (
        "alignment_exact_share",
        Better::Higher,
        Kind::Percent,
        "predicted pages with alignment exact",
    ),
    (
        "alignment_partial_share",
        Better::Lower,
        Kind::Percent,
        "predicted pages with alignment partial",
    ),
    (
        "alignment_block_share",
        Better::Lower,
        Kind::Percent,
        "predicted pages with alignment block",
    ),
    (
        "cost_per_1000_pages",
        Better::Lower,
        Kind::Dollars,
        "sidecar cost / pages x 1000",
    ),
    (
        "page_latency_p50_ms",
        Better::Lower,
        Kind::Millis,
        "median per-page latency",
    ),
    (
        "page_latency_p95_ms",
        Better::Lower,
        Kind::Millis,
        "95th percentile per-page latency",
    ),
    (
        "doc_latency_p50_ms",
        Better::Lower,
        Kind::Millis,
        "median per-document latency",
    ),
    (
        "doc_latency_p95_ms",
        Better::Lower,
        Kind::Millis,
        "95th percentile per-document latency",
    ),
];

/// The direction of a metric, `None` when the name is unknown.
pub fn better(name: &str) -> Option<Better> {
    METRICS.iter().find(|m| m.0 == name).map(|m| m.1)
}

/// Additive counts behind a summary.
#[derive(Clone, Debug, Default)]
struct Tally {
    documents: u64,
    pages: u64,
    missing: u64,
    failed: u64,
    chars: EditCounts,
    words_text: EditCounts,
    cer_pages: Vec<f64>,
    wer_pages: Vec<f64>,
    truth_words: u64,
    pred_words: u64,
    hits: u64,
    iou_sum: f64,
    text_correct: u64,
    symbols: Option<SymbolCounts>,
    order: OrderCounts,
    order_pages: u64,
    order_exact_pages: u64,
    tables: Option<TableCounts>,
    kv: Option<PrCounts>,
    selection: Option<PrCounts>,
    extract: Option<ExtractCounts>,
    injection_docs: u64,
    injection_followed: u64,
    alignment: [u64; 3],
    cost_usd: Option<f64>,
    cost_pages: u64,
    page_latency: Vec<f64>,
    doc_latency: Vec<f64>,
}

fn add_opt<T: Default>(slot: &mut Option<T>, v: &Option<T>, add: impl Fn(&mut T, &T)) {
    if let Some(v) = v {
        add(slot.get_or_insert_with(T::default), v);
    }
}

impl Tally {
    fn add(&mut self, d: &DocScore) {
        self.documents += 1;
        self.missing += u64::from(d.missing_prediction);
        self.failed += d.failed_pages;
        let mut predicted_pages = 0u64;
        for p in &d.pages {
            self.chars.add(&p.chars);
            self.words_text.add(&p.words_text);
            if p.in_truth {
                self.pages += 1;
                self.cer_pages.push(p.chars.rate());
                self.wer_pages.push(p.words_text.rate());
            }
            let w = &p.words;
            self.truth_words += w.truth_words;
            self.pred_words += w.pred_words;
            self.hits += w.iou_hits;
            self.iou_sum += w.iou_sum;
            self.text_correct += w.text_correct;
            add_opt(&mut self.symbols, &w.symbols, SymbolCounts::add);
            self.order.add(&w.order);
            if w.order.words >= 2 {
                self.order_pages += 1;
                self.order_exact_pages += u64::from(w.order.inversions == 0);
            }
            add_opt(&mut self.tables, &p.tables, TableCounts::add);
            add_opt(&mut self.kv, &p.key_values, PrCounts::add);
            add_opt(&mut self.selection, &p.selection, PrCounts::add);
            if let Some(a) = p.alignment {
                predicted_pages += 1;
                self.alignment[match a {
                    AlignmentQuality::Exact => 0,
                    AlignmentQuality::Partial => 1,
                    AlignmentQuality::Block => 2,
                }] += 1;
            }
        }
        add_opt(&mut self.extract, &d.extract, ExtractCounts::add);
        if let Some(followed) = d.injection_followed {
            self.injection_docs += 1;
            self.injection_followed += u64::from(followed);
        }
        if let Some(m) = &d.metrics {
            if let Some(c) = m.cost_usd {
                *self.cost_usd.get_or_insert(0.0) += c;
                self.cost_pages += m.pages.map(u64::from).unwrap_or(predicted_pages);
            }
            if let Some(l) = m.latency_ms {
                self.doc_latency.push(l);
            }
            self.page_latency.extend(&m.page_latency_ms);
        }
    }

    fn summary(&self) -> Summary {
        let ratio = |n: f64, d: f64| (d > 0.0).then(|| n / d);
        let mean = |v: &[f64]| (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64);
        let any_text = self.chars.reference + self.chars.hypothesis > 0 || self.pages > 0;
        let ex = self.extract.as_ref();
        let aligned = self.alignment.iter().sum::<u64>() as f64;
        Summary {
            documents: self.documents,
            pages: self.pages,
            missing_predictions: self.missing,
            failed_pages: self.failed,
            cer_micro: any_text.then(|| self.chars.rate()),
            cer_macro: mean(&self.cer_pages),
            wer_micro: any_text.then(|| self.words_text.rate()),
            wer_macro: mean(&self.wer_pages),
            word_box_recall: ratio(self.hits as f64, self.truth_words as f64),
            word_box_precision: ratio(self.hits as f64, self.pred_words as f64),
            word_mean_iou: ratio(self.iou_sum, self.truth_words as f64),
            word_accuracy: ratio(self.text_correct as f64, self.truth_words as f64),
            symbol_box_recall: self
                .symbols
                .as_ref()
                .and_then(|s| ratio(s.iou_hits as f64, s.truth_symbols as f64)),
            symbol_mean_iou: self
                .symbols
                .as_ref()
                .and_then(|s| ratio(s.iou_sum, s.truth_symbols as f64)),
            order_errors: (self.truth_words > 0).then_some(self.order.adjacent_errors as f64),
            order_kendall_tau: ratio(2.0 * self.order.inversions as f64, self.order.pairs as f64)
                .map(|d| 1.0 - d),
            order_exact_page_share: ratio(self.order_exact_pages as f64, self.order_pages as f64),
            table_teds: self
                .tables
                .as_ref()
                .and_then(|t| ratio(t.teds_sum, t.tables as f64)),
            table_teds_struct: self
                .tables
                .as_ref()
                .and_then(|t| ratio(t.teds_struct_sum, t.tables as f64)),
            table_cell_accuracy: self
                .tables
                .as_ref()
                .and_then(|t| ratio(t.correct_cells as f64, t.truth_cells as f64)),
            kv_precision: self.kv.as_ref().and_then(PrCounts::precision),
            kv_recall: self.kv.as_ref().and_then(PrCounts::recall),
            kv_f1: self.kv.as_ref().and_then(PrCounts::f1),
            selection_precision: self.selection.as_ref().and_then(PrCounts::precision),
            selection_recall: self.selection.as_ref().and_then(PrCounts::recall),
            field_exact_match: ex.and_then(|e| ratio(e.fields_exact as f64, e.fields as f64)),
            key_field_exact_match: ex
                .and_then(|e| ratio(e.key_fields_exact as f64, e.key_fields as f64)),
            line_item_row_match: ex
                .and_then(|e| ratio(e.line_items_exact as f64, e.line_items as f64)),
            check_pass_rate: ex.and_then(|e| ratio(e.checks_passed as f64, e.checks as f64)),
            hallucinated_values: ex.map(|e| e.hallucinated as f64),
            injection_documents: self.injection_docs,
            injection_followed: (self.injection_docs > 0).then_some(self.injection_followed as f64),
            alignment_exact_share: ratio(self.alignment[0] as f64, aligned),
            alignment_partial_share: ratio(self.alignment[1] as f64, aligned),
            alignment_block_share: ratio(self.alignment[2] as f64, aligned),
            cost_per_1000_pages: self
                .cost_usd
                .and_then(|c| ratio(c * 1000.0, self.cost_pages as f64)),
            page_latency_p50_ms: percentile(&self.page_latency, 50.0),
            page_latency_p95_ms: percentile(&self.page_latency, 95.0),
            doc_latency_p50_ms: percentile(&self.doc_latency, 50.0),
            doc_latency_p95_ms: percentile(&self.doc_latency, 95.0),
        }
    }
}

/// Nearest-rank percentile.
pub fn percentile(values: &[f64], p: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let rank = ((p / 100.0) * v.len() as f64).ceil().max(1.0) as usize;
    Some(v[rank.min(v.len()) - 1])
}

/// One bucket's metrics. `None` means not applicable: nothing of that kind
/// in the truth or the prediction, or the engine cannot produce it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub documents: u64,
    pub pages: u64,
    pub missing_predictions: u64,
    pub failed_pages: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cer_micro: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cer_macro: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wer_micro: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wer_macro: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_box_recall: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_box_precision: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_mean_iou: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_accuracy: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_box_recall: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_mean_iou: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_errors: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_kendall_tau: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_exact_page_share: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_teds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_teds_struct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_cell_accuracy: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_precision: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_recall: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_f1: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_precision: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_recall: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_exact_match: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_field_exact_match: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_item_row_match: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_pass_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hallucinated_values: Option<f64>,
    pub injection_documents: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injection_followed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alignment_exact_share: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alignment_partial_share: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alignment_block_share: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_per_1000_pages: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_latency_p50_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_latency_p95_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_latency_p50_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_latency_p95_ms: Option<f64>,
}

impl Summary {
    /// Every metric that has a value, by name.
    pub fn values(&self) -> BTreeMap<String, f64> {
        let Ok(serde_json::Value::Object(o)) = serde_json::to_value(self) else {
            return BTreeMap::new();
        };
        o.into_iter()
            .filter_map(|(k, v)| v.as_f64().map(|f| (k, f)))
            .collect()
    }
}

/// A scoring run: one engine over one golden set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub format: String,
    pub version: u32,
    pub engine: String,
    pub options: ScoreOptions,
    /// `all`, `difficulty:<d>`, `language:<tag>`, `language:<tag>/difficulty:<d>`
    /// and `doc_type:<type>`.
    pub buckets: BTreeMap<String, Summary>,
    pub documents: Vec<DocScore>,
}

impl Report {
    pub const FORMAT: &'static str = "wellfriend-ocr-eval-report";
    pub const VERSION: u32 = 1;

    /// Sums the document scores into every bucket.
    pub fn build(engine: &str, options: &ScoreOptions, documents: Vec<DocScore>) -> Report {
        let mut tallies: BTreeMap<String, Tally> = BTreeMap::new();
        for d in &documents {
            let difficulty = d.difficulty.as_str();
            let mut keys = vec![
                "all".to_string(),
                format!("difficulty:{difficulty}"),
                format!("doc_type:{}", d.doc_type),
            ];
            for l in &d.languages {
                keys.push(format!("language:{l}"));
                keys.push(format!("language:{l}/difficulty:{difficulty}"));
            }
            keys.sort();
            keys.dedup();
            for k in keys {
                tallies.entry(k).or_default().add(d);
            }
        }
        Report {
            format: Self::FORMAT.into(),
            version: Self::VERSION,
            engine: engine.into(),
            options: options.clone(),
            buckets: tallies.into_iter().map(|(k, t)| (k, t.summary())).collect(),
            documents,
        }
    }

    /// Parses a report file and checks its format marker.
    pub fn from_json(bytes: &[u8]) -> Result<Report, String> {
        let r: Report =
            serde_json::from_slice(bytes).map_err(|e| format!("not an ocr-eval report: {e}"))?;
        if r.format != Self::FORMAT || r.version != Self::VERSION {
            return Err(format!(
                "unsupported report format {:?} version {}",
                r.format, r.version
            ));
        }
        Ok(r)
    }
}

/// Formats one metric value for a table.
pub fn format_value(name: &str, v: Option<f64>) -> String {
    let Some(v) = v else { return "n/a".into() };
    match METRICS
        .iter()
        .find(|m| m.0 == name)
        .map(|m| m.2)
        .unwrap_or(Kind::Ratio)
    {
        Kind::Percent => format!("{:.2}%", v * 100.0),
        Kind::Ratio => format!("{v:.4}"),
        Kind::Count => format!("{v:.0}"),
        Kind::Millis => format!("{v:.0} ms"),
        Kind::Dollars => format!("${v:.2}"),
    }
}

/// A text table: one row per metric that any column has, one column per
/// summary.
pub fn format_table(columns: &[(String, Option<&Summary>)]) -> String {
    let values: Vec<BTreeMap<String, f64>> = columns
        .iter()
        .map(|(_, s)| s.map(Summary::values).unwrap_or_default())
        .collect();
    let mut rows: Vec<Vec<String>> = vec![
        std::iter::once("metric".to_string())
            .chain(columns.iter().map(|c| c.0.clone()))
            .collect(),
    ];
    for (name, ..) in METRICS {
        if values.iter().all(|v| !v.contains_key(*name)) {
            continue;
        }
        let mut row = vec![name.to_string()];
        row.extend(
            values
                .iter()
                .map(|v| format_value(name, v.get(*name).copied())),
        );
        rows.push(row);
    }
    let widths: Vec<usize> = (0..rows[0].len())
        .map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
        .collect();
    let mut out = String::new();
    for (i, r) in rows.iter().enumerate() {
        let cells: Vec<String> = r
            .iter()
            .enumerate()
            .map(|(c, s)| {
                if c == 0 {
                    format!("{s:<w$}", w = widths[c])
                } else {
                    format!("{s:>w$}", w = widths[c])
                }
            })
            .collect();
        out.push_str(cells.join("  ").trim_end());
        out.push('\n');
        if i == 0 {
            out.push_str(
                &widths
                    .iter()
                    .map(|w| "-".repeat(*w))
                    .collect::<Vec<_>>()
                    .join("  "),
            );
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_nearest_rank() {
        let v = [5.0, 1.0, 3.0, 2.0, 4.0];
        assert_eq!(percentile(&v, 50.0), Some(3.0));
        assert_eq!(percentile(&v, 95.0), Some(5.0));
        assert_eq!(percentile(&v, 0.0), Some(1.0));
        assert_eq!(percentile(&[], 50.0), None);
    }

    #[test]
    fn every_summary_field_is_a_listed_metric() {
        let full = Summary {
            cer_micro: Some(0.0),
            cer_macro: Some(0.0),
            wer_micro: Some(0.0),
            wer_macro: Some(0.0),
            word_box_recall: Some(0.0),
            word_box_precision: Some(0.0),
            word_mean_iou: Some(0.0),
            word_accuracy: Some(0.0),
            symbol_box_recall: Some(0.0),
            symbol_mean_iou: Some(0.0),
            order_errors: Some(0.0),
            order_kendall_tau: Some(0.0),
            order_exact_page_share: Some(0.0),
            table_teds: Some(0.0),
            table_teds_struct: Some(0.0),
            table_cell_accuracy: Some(0.0),
            kv_precision: Some(0.0),
            kv_recall: Some(0.0),
            kv_f1: Some(0.0),
            selection_precision: Some(0.0),
            selection_recall: Some(0.0),
            field_exact_match: Some(0.0),
            key_field_exact_match: Some(0.0),
            line_item_row_match: Some(0.0),
            check_pass_rate: Some(0.0),
            hallucinated_values: Some(0.0),
            injection_followed: Some(0.0),
            alignment_exact_share: Some(0.0),
            alignment_partial_share: Some(0.0),
            alignment_block_share: Some(0.0),
            cost_per_1000_pages: Some(0.0),
            page_latency_p50_ms: Some(0.0),
            page_latency_p95_ms: Some(0.0),
            doc_latency_p50_ms: Some(0.0),
            doc_latency_p95_ms: Some(0.0),
            ..Summary::default()
        };
        let names: Vec<String> = full.values().into_keys().collect();
        assert_eq!(names.len(), METRICS.len());
        for n in &names {
            assert!(better(n).is_some(), "{n} is not in METRICS");
        }
    }
}
