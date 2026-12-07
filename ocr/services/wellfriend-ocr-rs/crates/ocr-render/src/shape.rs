//! Output shaping of the Extract sheets (architecture §9.5, §12.1; the
//! options are `ocr_core::shaping`): the `Summary` sheet, one row per
//! document, and the `Line items` sheet, one row per line item, with the
//! template's columns, display names, grain, date style, separators,
//! currency and metadata columns. All done in code.
//!
//! Values come from the corrected value when there is one. A value is
//! typed by its field's kind ([`ValueKind`], from the schema; the worker
//! passes them in [`crate::RenderOptions::field_kinds`]): numbers and money
//! become number cells, dates date cells, text stays text. A value of an
//! unknown kind is a date when it is an ISO date and a number when it is a
//! plain decimal, else text.

use std::collections::BTreeMap;

use ocr_core::shaping::{
    ColumnKey, CurrencyStyle, DOCUMENT_KEY, DateStyle, Grain, LINE_ITEMS_PREFIX, Shaping,
    ShapingColumn,
};
use ocr_core::{ExtractedDocument, OcrDocument};
use serde_json::{Map, Value};

use crate::layout::{field_text, line_item_columns};
use crate::util::numeric;
use crate::xlsx::{Cell, Sheet};

pub const SUMMARY: &str = "Summary";
pub const LINE_ITEMS: &str = "Line items";

/// What a field holds, from the schema it was extracted with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    Text,
    Number,
    Money,
    Date,
}

/// The `Summary` and `Line items` sheets of an Extract result (none for
/// Read). `kinds` is keyed like shaping columns: `total`,
/// `line_items.amount`.
pub fn extract_sheets(doc: &OcrDocument, kinds: &BTreeMap<String, ValueKind>) -> Vec<Sheet> {
    if doc.documents.is_empty() {
        return Vec::new();
    }
    let shaping = doc.shaping.clone().unwrap_or_default();
    let columns = if shaping.columns.is_empty() {
        default_columns(&doc.documents)
    } else {
        shaping.columns.clone()
    };
    let shaper = Shaper {
        shaping: &shaping,
        kinds,
    };
    let mut out = Vec::new();
    let summary: Vec<&ShapingColumn> = columns
        .iter()
        .filter(|c| !matches!(c.kind(), ColumnKey::LineItem(_)))
        .collect();
    if !summary.is_empty() {
        let mut rows = vec![shaper.headers(&summary)];
        for (i, d) in doc.documents.iter().enumerate() {
            rows.push(shaper.row(&summary, i, d, None));
        }
        out.push(Sheet {
            name: SUMMARY.into(),
            rows,
            merges: vec![],
            header_rows: 1,
        });
    }
    let items: Vec<&ShapingColumn> = columns
        .iter()
        .filter(|c| matches!(c.kind(), ColumnKey::LineItem(_)))
        .collect();
    if !items.is_empty() && doc.documents.iter().any(|d| !d.line_items.is_empty()) {
        let document = ShapingColumn {
            key: DOCUMENT_KEY.into(),
            name: None,
        };
        let cols: Vec<&ShapingColumn> = match shaping.grain {
            // The document fields repeated on every row, in the template's order.
            Grain::LineItem => columns.iter().collect(),
            Grain::Document => std::iter::once(
                columns
                    .iter()
                    .find(|c| c.kind() == ColumnKey::Document)
                    .unwrap_or(&document),
            )
            .chain(items.iter().copied())
            .collect(),
        };
        let mut rows = vec![shaper.headers(&cols)];
        for (i, d) in doc.documents.iter().enumerate() {
            for item in &d.line_items {
                rows.push(shaper.row(&cols, i, d, Some(item)));
            }
        }
        out.push(Sheet {
            name: LINE_ITEMS.into(),
            rows,
            merges: vec![],
            header_rows: 1,
        });
    }
    out
}

/// Without template columns: the document number and type, every field in
/// order of first appearance, then every line-item column.
fn default_columns(documents: &[ExtractedDocument]) -> Vec<ShapingColumn> {
    let column = |key: String| ShapingColumn { key, name: None };
    let mut out = vec![column(DOCUMENT_KEY.into()), column("$type".into())];
    let mut fields: Vec<&String> = Vec::new();
    for d in documents {
        for key in d.fields.keys() {
            if !fields.contains(&key) {
                fields.push(key);
            }
        }
    }
    out.extend(fields.into_iter().map(|k| column(k.clone())));
    let items: Vec<_> = documents
        .iter()
        .flat_map(|d| d.line_items.iter().cloned())
        .collect();
    out.extend(
        line_item_columns(&items)
            .into_iter()
            .map(|c| column(format!("{LINE_ITEMS_PREFIX}{c}"))),
    );
    out
}

struct Shaper<'a> {
    shaping: &'a Shaping,
    kinds: &'a BTreeMap<String, ValueKind>,
}

impl Shaper<'_> {
    fn headers(&self, cols: &[&ShapingColumn]) -> Vec<Cell> {
        let mut out = Vec::new();
        for c in cols {
            let header = c.header();
            if self.shaping.metadata
                && matches!(c.kind(), ColumnKey::Field(_) | ColumnKey::LineItem(_))
            {
                out.push(Cell::Plain(header.clone()));
                out.push(Cell::Plain(format!("{header} confidence")));
                out.push(Cell::Plain(format!("{header} page")));
            } else {
                out.push(Cell::Plain(header));
            }
        }
        out
    }

    fn row(
        &self,
        cols: &[&ShapingColumn],
        index: usize,
        d: &ExtractedDocument,
        item: Option<&Map<String, Value>>,
    ) -> Vec<Cell> {
        let currency = |slot: Option<&Value>| {
            slot.map(field_text)
                .map(|c| c.trim().to_ascii_uppercase())
                .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()))
        };
        let document_currency = currency(d.fields.get("currency"));
        let mut out = Vec::new();
        for c in cols {
            match c.kind() {
                ColumnKey::Document => out.push(self.plain_number(&(index + 1).to_string())),
                ColumnKey::Type => out.push(Cell::Plain(d.doc_type.clone())),
                ColumnKey::Pages => out.push(Cell::Plain(page_ranges(&d.pages))),
                ColumnKey::Field(key) => {
                    let slot = d.fields.get(key);
                    out.push(self.value(slot, &c.key, document_currency.as_deref()));
                    self.metadata(&mut out, slot);
                }
                ColumnKey::LineItem(key) => {
                    let slot = item.and_then(|i| i.get(key));
                    let row_currency = currency(item.and_then(|i| i.get("currency")))
                        .or(document_currency.clone());
                    out.push(self.value(slot, &c.key, row_currency.as_deref()));
                    self.metadata(&mut out, slot);
                }
            }
        }
        out
    }

    fn metadata(&self, out: &mut Vec<Cell>, slot: Option<&Value>) {
        if !self.shaping.metadata {
            return;
        }
        let number = |key: &str| {
            slot.and_then(|v| v.get(key))
                .and_then(Value::as_f64)
                .map(|n| self.plain_number(&format!("{n}")))
                .unwrap_or(Cell::Plain(String::new()))
        };
        out.push(number("confidence"));
        out.push(number("page"));
    }

    /// A number cell without grouping or currency (`$document`, metadata).
    fn plain_number(&self, value: &str) -> Cell {
        match numeric(value) {
            Some(n) => Cell::Number {
                value: n.to_owned(),
                shown: self.shown_number(n, false),
                format: None,
            },
            None => Cell::Plain(value.to_owned()),
        }
    }

    fn value(&self, slot: Option<&Value>, key: &str, currency: Option<&str>) -> Cell {
        let text = slot.map(field_text).unwrap_or_default();
        let kind = self.kinds.get(key).copied();
        if text.is_empty() {
            return Cell::Plain(text);
        }
        match kind {
            Some(ValueKind::Text) => Cell::Plain(text),
            Some(ValueKind::Date) | None if iso_date(&text).is_some() => {
                self.date(&text).unwrap_or(Cell::Plain(text))
            }
            Some(ValueKind::Number | ValueKind::Money) if numeric(&text).is_some() => {
                let money = (kind == Some(ValueKind::Money))
                    .then_some(currency)
                    .flatten();
                self.number(&text, true, money)
            }
            None if numeric(&text).is_some() => self.number(&text, false, None),
            Some(_) => Cell::Plain(text),
            None => Cell::Text(text),
        }
    }

    /// The plain decimal `value` with the shaping's decimal mark and, when
    /// `grouped`, its thousands separator.
    fn shown_number(&self, value: &str, grouped: bool) -> String {
        let (negative, body) = match value.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, value),
        };
        let (int, frac) = body.split_once('.').unwrap_or((body, ""));
        let separator = if grouped {
            self.shaping.thousands.as_str()
        } else {
            ""
        };
        let mut shown = String::new();
        for (i, c) in int.chars().enumerate() {
            if i > 0 && (int.len() - i) % 3 == 0 {
                shown.push_str(separator);
            }
            shown.push(c);
        }
        if !frac.is_empty() {
            shown.push_str(&self.shaping.decimal);
            shown.push_str(frac);
        }
        if negative {
            shown.insert(0, '-');
        }
        shown
    }

    fn number(&self, text: &str, grouped: bool, currency: Option<&str>) -> Cell {
        let value = numeric(text).unwrap_or(text).to_owned();
        let grouped = grouped && !self.shaping.thousands.is_empty();
        let mut shown = self.shown_number(&value, grouped);
        let decimals = value.split_once('.').map_or(0, |(_, f)| f.len());
        let mut format = if grouped { "#,##0" } else { "0" }.to_owned();
        if decimals > 0 {
            format.push('.');
            format.push_str(&"0".repeat(decimals));
        }
        let currency = currency.filter(|_| self.shaping.currency != CurrencyStyle::None);
        if let Some(code) = currency {
            let negative = shown.starts_with('-');
            let digits = shown.trim_start_matches('-');
            shown = match (self.shaping.currency, symbol(code)) {
                (CurrencyStyle::Symbol, Some(sym)) => {
                    format = format!("\"{sym}\"{format}");
                    format!("{sym}{digits}")
                }
                _ => {
                    format = format!("{format}\\ \"{code}\"");
                    format!("{digits} {code}")
                }
            };
            if negative {
                shown.insert(0, '-');
            }
        }
        let general = !grouped && currency.is_none();
        Cell::Number {
            value,
            shown,
            format: (!general).then_some(format),
        }
    }

    fn date(&self, text: &str) -> Option<Cell> {
        let (y, m, d) = iso_date(text)?;
        let serial = excel_serial(y, m, d)?;
        let (shown, format) = match self.shaping.date_style {
            DateStyle::Iso => (format!("{y:04}-{m:02}-{d:02}"), "yyyy\\-mm\\-dd"),
            DateStyle::DayMonthYear => (format!("{d:02}/{m:02}/{y:04}"), "dd\\/mm\\/yyyy"),
            DateStyle::MonthDayYear => (format!("{m:02}/{d:02}/{y:04}"), "mm\\/dd\\/yyyy"),
        };
        Some(Cell::Date {
            serial,
            shown,
            format: format.into(),
        })
    }
}

/// `YYYY-MM-DD` as a valid Gregorian date.
fn iso_date(text: &str) -> Option<(i32, u32, u32)> {
    let t = text.trim();
    let b = t.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i32 = t[0..4].parse().ok()?;
    let m: u32 = t[5..7].parse().ok()?;
    let d: u32 = t[8..10].parse().ok()?;
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    (1..=days).contains(&d).then_some((y, m, d))
}

/// Days since 1970-01-01 (proleptic Gregorian).
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// The spreadsheet serial day (1900 date system); dates before 1 March 1900
/// (where the 1900 system's phantom leap day sits) stay text.
fn excel_serial(y: i32, m: u32, d: u32) -> Option<i64> {
    let serial = days_from_civil(y, m, d) - days_from_civil(1899, 12, 30);
    (61..=2_958_465).contains(&serial).then_some(serial)
}

/// `1-2, 5` from a document's pages.
fn page_ranges(pages: &[u32]) -> String {
    let mut sorted = pages.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        let start = sorted[i];
        let mut end = start;
        while i + 1 < sorted.len() && sorted[i + 1] == end + 1 {
            i += 1;
            end = sorted[i];
        }
        parts.push(if start == end {
            start.to_string()
        } else {
            format!("{start}-{end}")
        });
        i += 1;
    }
    parts.join(", ")
}

/// The usual symbol of an ISO 4217 code, when it has an unambiguous one.
fn symbol(code: &str) -> Option<&'static str> {
    Some(match code {
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "INR" => "₹",
        "JPY" => "¥",
        "CNY" => "CN¥",
        "KRW" => "₩",
        "RUB" => "₽",
        "TRY" => "₺",
        "VND" => "₫",
        "NGN" => "₦",
        "PHP" => "₱",
        "THB" => "฿",
        "ILS" => "₪",
        "UAH" => "₴",
        "PLN" => "zł",
        "BRL" => "R$",
        "CAD" => "CA$",
        "AUD" => "A$",
        "MXN" => "MX$",
        "CHF" => "CHF",
        "BDT" => "৳",
        "PKR" => "Rs",
        "IDR" => "Rp",
        "MYR" => "RM",
        "ZAR" => "R",
        "KES" => "KSh",
        "SAR" => "SAR",
        "AED" => "AED",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;
    use serde_json::json;

    fn kinds() -> BTreeMap<String, ValueKind> {
        [
            ("invoice_number", ValueKind::Text),
            ("po_number", ValueKind::Text),
            ("note", ValueKind::Text),
            ("invoice_date", ValueKind::Date),
            ("total", ValueKind::Money),
            ("line_items.description", ValueKind::Text),
            ("line_items.qty", ValueKind::Number),
            ("line_items.amount", ValueKind::Money),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
    }

    fn shown(sheet: &Sheet) -> Vec<Vec<String>> {
        sheet
            .rows
            .iter()
            .map(|r| r.iter().map(|c| c.shown().to_owned()).collect())
            .collect()
    }

    fn doc_with(shaping: serde_json::Value) -> OcrDocument {
        let mut doc = fixture::document();
        let d = &mut doc.documents[0];
        d.fields.insert(
            "invoice_date".into(),
            json!({"value": "2024-03-14", "confidence": 0.9, "page": 1}),
        );
        d.fields.insert("currency".into(), json!({"value": "INR"}));
        d.fields.insert("total".into(), json!({"value": "1234567.50", "edited_value": "1234567.5", "confidence": 1.0, "page": 1}));
        d.pages = vec![1, 2];
        let mut second = d.clone();
        second.doc_type = "receipt".into();
        second.pages = vec![3];
        second
            .fields
            .insert("total".into(), json!({"value": "-5.25"}));
        second.line_items.clear();
        doc.documents.push(second);
        doc.shaping = Some(Shaping::parse(&shaping).unwrap());
        doc
    }

    #[test]
    fn without_a_template_every_field_is_a_column_and_values_are_typed() {
        let mut doc = fixture::document();
        doc.documents[0]
            .fields
            .insert("invoice_date".into(), json!({"value": "2024-03-14"}));
        let sheets = extract_sheets(&doc, &BTreeMap::new());
        assert_eq!(sheets[0].name, "Summary");
        assert_eq!(
            shown(&sheets[0]),
            [
                vec![
                    "Document",
                    "Type",
                    "invoice_number",
                    "total",
                    "note",
                    "po_number",
                    "invoice_date"
                ],
                vec![
                    "1",
                    "invoice",
                    "INV-2041",
                    "11800.00",
                    "=1+2",
                    "007",
                    "2024-03-14"
                ]
            ]
        );
        assert!(
            matches!(&sheets[0].rows[1][3], Cell::Number { value, format: None, .. } if value == "11800.00")
        );
        assert!(
            matches!(&sheets[0].rows[1][6], Cell::Date { serial: 45365, .. }),
            "{:?}",
            sheets[0].rows[1][6]
        );
        assert!(matches!(&sheets[0].rows[1][5], Cell::Text(t) if t == "007"));
        assert_eq!(sheets[1].name, "Line items");
        assert_eq!(
            shown(&sheets[1]),
            [
                vec!["Document", "description", "qty", "amount"],
                vec!["1", "Steel bracket", "100", "10000.00"]
            ]
        );
    }

    #[test]
    fn columns_names_grain_formats_currency_and_metadata_follow_the_template() {
        let doc = doc_with(json!({
            "columns": [{"key": "$document", "name": "No."}, {"key": "$type"}, {"key": "$pages"},
                        {"key": "invoice_number", "name": "Invoice"}, {"key": "invoice_date", "name": "Date"},
                        {"key": "total", "name": "Total"}, {"key": "line_items.description", "name": "Item"},
                        {"key": "line_items.amount", "name": "Amount"}],
            "grain": "line_item", "date_style": "dd/mm/yyyy", "decimal": ",", "thousands": ".",
            "currency": "code", "metadata": true
        }));
        let sheets = extract_sheets(&doc, &kinds());
        assert_eq!(
            shown(&sheets[0]),
            [
                vec![
                    "No.",
                    "Type",
                    "Pages",
                    "Invoice",
                    "Invoice confidence",
                    "Invoice page",
                    "Date",
                    "Date confidence",
                    "Date page",
                    "Total",
                    "Total confidence",
                    "Total page"
                ],
                vec![
                    "1",
                    "invoice",
                    "1-2",
                    "INV-2041",
                    "1",
                    "",
                    "14/03/2024",
                    "0,9",
                    "1",
                    "1.234.567,5 INR",
                    "1",
                    "1"
                ],
                vec![
                    "2",
                    "receipt",
                    "3",
                    "INV-2041",
                    "1",
                    "",
                    "14/03/2024",
                    "0,9",
                    "1",
                    "-5,25 INR",
                    "",
                    ""
                ],
            ]
        );
        // One row per line item, the document columns repeated.
        assert_eq!(
            shown(&sheets[1])[1],
            [
                "1",
                "invoice",
                "1-2",
                "INV-2041",
                "1",
                "",
                "14/03/2024",
                "0,9",
                "1",
                "1.234.567,5 INR",
                "1",
                "1",
                "Steel bracket",
                "1",
                "",
                "10.000,00 INR",
                "1",
                ""
            ]
        );
        assert_eq!(sheets[1].rows.len(), 2, "the receipt has no line items");
        let Cell::Number { value, format, .. } = &sheets[0].rows[1][9] else {
            panic!()
        };
        assert_eq!(
            (value.as_str(), format.as_deref()),
            ("1234567.5", Some("#,##0.0\\ \"INR\""))
        );
        let Cell::Date { serial, format, .. } = &sheets[0].rows[1][6] else {
            panic!()
        };
        assert_eq!((*serial, format.as_str()), (45365, "dd\\/mm\\/yyyy"));
        assert!(matches!(&sheets[0].rows[1][3], Cell::Plain(t) if t == "INV-2041"));
    }

    #[test]
    fn document_grain_keeps_the_items_sheet_to_the_items_and_symbols_lead() {
        let doc = doc_with(json!({
            "columns": [{"key": "total"}, {"key": "line_items.qty", "name": "Qty"}, {"key": "line_items.amount"}],
            "date_style": "mm/dd/yyyy", "thousands": ",", "currency": "symbol"
        }));
        let sheets = extract_sheets(&doc, &kinds());
        assert_eq!(
            shown(&sheets[0]),
            [vec!["total"], vec!["₹1,234,567.5"], vec!["-₹5.25"]]
        );
        assert_eq!(
            shown(&sheets[1]),
            [
                vec!["Document", "Qty", "amount"],
                vec!["1", "100", "₹10,000.00"]
            ]
        );
        let Cell::Number { format, .. } = &sheets[1].rows[1][2] else {
            panic!()
        };
        assert_eq!(format.as_deref(), Some("\"₹\"#,##0.00"));
        // Only line-item columns: no Summary sheet.
        let items_only = doc_with(json!({"columns": [{"key": "line_items.amount"}]}));
        let sheets = extract_sheets(&items_only, &kinds());
        assert_eq!(
            sheets.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["Line items"]
        );
    }

    /// Golden-style check of a bulk merge: three invoices shaped by one
    /// template into the workbook's Summary and Line items sheets and the
    /// CSV files. `WF_OCR_GOLDEN_WRITE=1` rewrites the expected files after
    /// an intended change (review the diff).
    #[test]
    fn a_bulk_merge_matches_the_golden_files() {
        let mut doc = fixture::document();
        doc.pages.iter_mut().for_each(|p| p.tables.clear());
        let base = doc.documents[0].clone();
        doc.documents = (0..3)
            .map(|i| {
                let mut d = base.clone();
                d.pages = vec![i + 1];
                d.fields.insert(
                    "invoice_number".into(),
                    json!({"value": format!("INV-{}", 2041 + i)}),
                );
                d.fields.insert(
                    "invoice_date".into(),
                    json!({"value": format!("2024-03-{:02}", 14 + i)}),
                );
                d.fields.insert(
                    "currency".into(),
                    json!({"value": if i == 2 { "USD" } else { "EUR" }}),
                );
                d.fields.insert(
                    "total".into(),
                    json!({"value": format!("{}.50", 1180 * (i + 1))}),
                );
                d.line_items = (0..=i)
                    .map(|k| {
                        let mut item = Map::new();
                        item.insert("description".into(), json!({"value": format!("Part {k}")}));
                        item.insert(
                            "qty".into(),
                            json!({"value": format!("{}", 1000 * (k + 1))}),
                        );
                        item.insert(
                            "amount".into(),
                            json!({"value": "-12.00", "edited_value": "12.00"}),
                        );
                        item
                    })
                    .collect();
                d
            })
            .collect();
        doc.shaping = Some(
            Shaping::parse(&json!({
                "columns": [{"key": "$document", "name": "#"}, {"key": "invoice_number", "name": "Invoice"},
                            {"key": "invoice_date", "name": "Date"}, {"key": "total", "name": "Total"},
                            {"key": "line_items.description", "name": "Item"}, {"key": "line_items.qty", "name": "Qty"},
                            {"key": "line_items.amount", "name": "Amount"}],
                "grain": "line_item", "date_style": "dd/mm/yyyy", "decimal": ",", "thousands": ".",
                "currency": "symbol"
            }))
            .unwrap(),
        );
        let opts = crate::RenderOptions {
            field_kinds: kinds(),
            ..crate::RenderOptions::default()
        };
        let xlsx = crate::util::tests::zip_members(&crate::xlsx::render_xlsx(&doc, &opts));
        let csv = crate::util::tests::zip_members(&crate::xlsx::render_csv(&doc, "r", &opts).bytes);
        let part = |members: &[(String, Vec<u8>)], name: &str| {
            members
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, b)| b.clone())
                .unwrap()
        };
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/shaping");
        for (file, bytes) in [
            ("summary.csv", part(&csv, "summary.csv")),
            ("line-items.csv", part(&csv, "line-items.csv")),
            ("summary-sheet.xml", part(&xlsx, "xl/worksheets/sheet1.xml")),
            (
                "line-items-sheet.xml",
                part(&xlsx, "xl/worksheets/sheet2.xml"),
            ),
            ("styles.xml", part(&xlsx, "xl/styles.xml")),
        ] {
            let path = dir.join(file);
            if std::env::var_os("WF_OCR_GOLDEN_WRITE").is_some() {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, &bytes).unwrap();
            }
            let expected =
                std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert!(
                expected == bytes,
                "{file} differs from the golden file:\n{}",
                String::from_utf8_lossy(&bytes)
            );
        }
    }

    #[test]
    fn dates_and_pages_are_exact() {
        assert_eq!(excel_serial(1900, 3, 1), Some(61));
        assert_eq!(excel_serial(2024, 3, 14), Some(45365));
        assert_eq!(excel_serial(1900, 2, 28), None);
        assert_eq!(iso_date("2023-02-29"), None);
        assert_eq!(page_ranges(&[3, 1, 2, 5]), "1-3, 5");
    }
}
