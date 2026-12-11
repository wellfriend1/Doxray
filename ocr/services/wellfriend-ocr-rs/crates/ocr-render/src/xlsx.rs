//! XLSX and CSV (architecture §9.5, §12): for Extract documents a
//! `Summary` sheet (one row per document) and a `Line items` sheet, shaped
//! by the template's output shaping ([`crate::shape`]), then one sheet /
//! file per table. Numbers and dates are typed cells (dates as date
//! serials with a date format); header rows are bold and frozen.
//!
//! **Spreadsheet-injection guard:** every text cell starting with `=`, `+`,
//! `-`, `@`, a tab or a carriage return gets a leading apostrophe
//! ([`crate::util::guard_cell`]); numeric and date cells are written as
//! numbers and never pass through the guard.
//!
//! The SpreadsheetML writer (`column_name`, the sheet, workbook, styles and
//! package parts) and the CSV writer are moved from
//! `wellfriend-execution-rs/tools-worker/src/ai/document_ir.rs`.

use std::borrow::Cow;
use std::collections::HashSet;

use ocr_core::OcrDocument;

use crate::RenderOptions;
use crate::layout::grid;
use crate::util::{guard_cell, numeric, xml_escape, zip};

/// One cell.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    /// Text; outside header rows a plain decimal is written as a number
    /// (table cells, values of unknown kind).
    Text(String),
    /// Text that stays text (fields the schema calls text).
    Plain(String),
    /// A number: `value` is the plain decimal the workbook stores, `shown`
    /// the text CSV writes, `format` the workbook number format (`None`:
    /// General).
    Number {
        value: String,
        shown: String,
        format: Option<String>,
    },
    /// A date: the workbook's serial day, the text CSV writes, and the
    /// workbook date format.
    Date {
        serial: i64,
        shown: String,
        format: String,
    },
}

impl Cell {
    /// The text a reader sees (CSV, and the column width).
    pub fn shown(&self) -> &str {
        match self {
            Cell::Text(t) | Cell::Plain(t) => t,
            Cell::Number { shown, .. } | Cell::Date { shown, .. } => shown,
        }
    }

    fn format(&self) -> Option<&str> {
        match self {
            Cell::Number { format, .. } => format.as_deref(),
            Cell::Date { format, .. } => Some(format),
            _ => None,
        }
    }
}

impl From<String> for Cell {
    fn from(text: String) -> Cell {
        Cell::Text(text)
    }
}

impl From<&str> for Cell {
    fn from(text: &str) -> Cell {
        Cell::Text(text.to_owned())
    }
}

/// One sheet (or CSV file) of rows.
#[derive(Clone, Debug, PartialEq)]
pub struct Sheet {
    pub name: String,
    pub rows: Vec<Vec<Cell>>,
    pub merges: Vec<(usize, usize, usize, usize)>,
    pub header_rows: usize,
}

/// The sheets of a result: `Summary` and `Line items` when the job
/// extracted documents, then the tables in reading order (`P{page}-T{n}`).
pub fn sheets(doc: &OcrDocument, opts: &RenderOptions) -> Vec<Sheet> {
    let mut out = crate::shape::extract_sheets(doc, &opts.field_kinds);
    let mut n = 0;
    for page in &doc.pages {
        for table in &page.tables {
            n += 1;
            let g = grid(table);
            if g.rows == 0 {
                continue;
            }
            out.push(Sheet {
                name: format!("P{}-T{n}", page.page_no),
                rows: g
                    .text
                    .into_iter()
                    .map(|r| r.into_iter().map(Cell::Text).collect())
                    .collect(),
                merges: g.merges,
                header_rows: g.header_rows,
            });
        }
    }
    out
}

/// Excel's limits: a workbook with a longer cell, or a sheet with more rows
/// or columns, is refused when opened. Text past them is cut with a visible
/// marker; the JSON outputs keep all of it.
pub const MAX_CELL_CHARS: usize = 32_767;
pub const MAX_ROWS: usize = 1_048_576;
pub const MAX_COLS: usize = 16_384;
const CELL_CUT: &str = "… [truncated: the full text is in the JSON output]";

/// `text` within [`MAX_CELL_CHARS`] (Excel counts UTF-16 units) once the
/// injection guard has added its apostrophe: cut on a character boundary,
/// ending in a marker.
fn fit_cell(text: &str) -> Cow<'_, str> {
    // UTF-16 units never outnumber UTF-8 bytes.
    if text.len() < MAX_CELL_CHARS || text.encode_utf16().count() < MAX_CELL_CHARS {
        return Cow::Borrowed(text);
    }
    let room = MAX_CELL_CHARS - 1 - CELL_CUT.encode_utf16().count();
    let mut units = 0;
    let end = text
        .char_indices()
        .find(|(_, c)| {
            units += c.len_utf16();
            units > room
        })
        .map_or(text.len(), |(at, _)| at);
    Cow::Owned(format!("{}{CELL_CUT}", &text[..end]))
}

/// `sheet` within `max_rows` × `max_cols`: rows past the limit become one
/// marker row, columns past it one marker cell per cut row, and merges that
/// reach past what is kept are dropped.
fn fit_sheet(sheet: &Sheet, max_rows: usize, max_cols: usize) -> Cow<'_, Sheet> {
    let wide = sheet.rows.iter().any(|row| row.len() > max_cols);
    if sheet.rows.len() <= max_rows && !wide {
        return Cow::Borrowed(sheet);
    }
    let kept_rows = if sheet.rows.len() > max_rows {
        max_rows - 1
    } else {
        sheet.rows.len()
    };
    let kept_cols = if wide { max_cols - 1 } else { max_cols };
    let mut rows: Vec<Vec<Cell>> = sheet.rows[..kept_rows]
        .iter()
        .map(|row| {
            if row.len() <= max_cols {
                return row.clone();
            }
            let mut cut = row[..kept_cols].to_vec();
            cut.push(Cell::Plain(format!(
                "[truncated: {} more columns; the full data is in the JSON output]",
                row.len() - kept_cols
            )));
            cut
        })
        .collect();
    if kept_rows < sheet.rows.len() {
        rows.push(vec![Cell::Plain(format!(
            "[truncated: {} more rows; the full data is in the JSON output]",
            sheet.rows.len() - kept_rows
        ))]);
    }
    Cow::Owned(Sheet {
        name: sheet.name.clone(),
        rows,
        merges: sheet
            .merges
            .iter()
            .copied()
            .filter(|&(_, _, r2, c2)| r2 < kept_rows && c2 < kept_cols)
            .collect(),
        header_rows: sheet.header_rows.min(kept_rows),
    })
}

fn column_name(index: usize) -> String {
    let mut name = String::new();
    let mut index = index + 1;
    while index > 0 {
        let remainder = (index - 1) % 26;
        index = (index - 1) / 26;
        name.insert(0, (b'A' + remainder as u8) as char);
    }
    name
}

/// The workbook's number formats, in order of first use; format `k` is
/// `numFmtId` 164 + k and cell style 2 + k.
fn number_formats(sheets: &[Cow<'_, Sheet>]) -> Vec<String> {
    let mut formats: Vec<String> = Vec::new();
    for cell in sheets.iter().flat_map(|s| s.rows.iter().flatten()) {
        if let Some(f) = cell.format()
            && !formats.iter().any(|seen| seen == f)
        {
            formats.push(f.to_owned());
        }
    }
    formats
}

fn sheet_xml(sheet: &Sheet, formats: &[String]) -> String {
    let width = sheet.rows.iter().map(Vec::len).max().unwrap_or(0);
    let cols = if width == 0 {
        String::new()
    } else {
        let widths: String = (0..width)
            .map(|c| {
                let chars = sheet
                    .rows
                    .iter()
                    .filter_map(|r| r.get(c))
                    .map(|v| v.shown().chars().count())
                    .max()
                    .unwrap_or(0);
                format!(
                    "<col min=\"{0}\" max=\"{0}\" width=\"{1}\" customWidth=\"1\"/>",
                    c + 1,
                    (chars + 2).clamp(8, 60)
                )
            })
            .collect();
        format!("<cols>{widths}</cols>")
    };
    let mut rows_xml = String::new();
    for (r_index, row) in sheet.rows.iter().enumerate() {
        let r = r_index + 1;
        let style = if r_index < sheet.header_rows {
            " s=\"1\""
        } else {
            ""
        };
        let cells: String = row
            .iter()
            .enumerate()
            .map(|(c, cell)| {
                let at = format!("{}{r}", column_name(c));
                let styled = |format: Option<&str>| match format.and_then(|f| formats.iter().position(|x| x == f)) {
                    Some(k) => format!(" s=\"{}\"", k + 2),
                    None => style.to_owned(),
                };
                let text = |value: &str| {
                    if value.is_empty() {
                        format!("<c r=\"{at}\"{style}/>")
                    } else {
                        format!("<c r=\"{at}\" t=\"inlineStr\"{style}><is><t xml:space=\"preserve\">{}</t></is></c>", xml_escape(&guard_cell(&fit_cell(value)), false))
                    }
                };
                match cell {
                    Cell::Text(value) => match numeric(value).filter(|_| r_index >= sheet.header_rows) {
                        Some(n) => format!("<c r=\"{at}\"{style}><v>{n}</v></c>"),
                        None => text(value),
                    },
                    Cell::Plain(value) => text(value),
                    Cell::Number { value, format, .. } => {
                        format!("<c r=\"{at}\"{}><v>{value}</v></c>", styled(format.as_deref()))
                    }
                    Cell::Date { serial, format, .. } => {
                        format!("<c r=\"{at}\"{}><v>{serial}</v></c>", styled(Some(format)))
                    }
                }
            })
            .collect();
        rows_xml.push_str(&format!("<row r=\"{r}\">{cells}</row>"));
    }
    let merge_xml = if sheet.merges.is_empty() {
        String::new()
    } else {
        let refs: String = sheet
            .merges
            .iter()
            .map(|&(r1, c1, r2, c2)| {
                format!(
                    "<mergeCell ref=\"{}{}:{}{}\"/>",
                    column_name(c1),
                    r1 + 1,
                    column_name(c2),
                    r2 + 1
                )
            })
            .collect();
        format!(
            "<mergeCells count=\"{}\">{refs}</mergeCells>",
            sheet.merges.len()
        )
    };
    let pane = if sheet.header_rows > 0 {
        format!(
            "<sheetViews><sheetView workbookViewId=\"0\"><pane ySplit=\"{0}\" topLeftCell=\"A{1}\" activePane=\"bottomLeft\" state=\"frozen\"/></sheetView></sheetViews>",
            sheet.header_rows,
            sheet.header_rows + 1
        )
    } else {
        String::new()
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">{pane}{cols}<sheetData>{rows_xml}</sheetData>{merge_xml}</worksheet>"
    )
}

/// Sheet names made valid and unique (Excel: ≤ 31 chars, no `[]:*?/\`).
fn sheet_names(sheets: &[Cow<'_, Sheet>]) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    sheets
        .iter()
        .map(|sheet| {
            let replaced: String = sheet
                .name
                .chars()
                .map(|c| if "[]:*?/\\".contains(c) { '-' } else { c })
                .take(31)
                .collect();
            let base = if replaced.is_empty() {
                "Sheet".to_owned()
            } else {
                replaced
            };
            let mut candidate = base.clone();
            let mut suffix = 2;
            while used.contains(&candidate.to_lowercase()) {
                candidate = format!("{}-{suffix}", base.chars().take(28).collect::<String>());
                suffix += 1;
            }
            used.insert(candidate.to_lowercase());
            candidate
        })
        .collect()
}

/// The styles part: Calibri, a bold header style, and one cell style per
/// number format.
fn styles_xml(formats: &[String]) -> String {
    let num_fmts = if formats.is_empty() {
        String::new()
    } else {
        let list: String = formats
            .iter()
            .enumerate()
            .map(|(k, f)| {
                format!(
                    "<numFmt numFmtId=\"{}\" formatCode=\"{}\"/>",
                    164 + k,
                    xml_escape(f, true)
                )
            })
            .collect();
        format!("<numFmts count=\"{}\">{list}</numFmts>", formats.len())
    };
    let xfs: String = (0..formats.len())
        .map(|k| format!("<xf numFmtId=\"{}\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\"/>", 164 + k))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">{num_fmts}<fonts count=\"2\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font><font><b/><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts><fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills><borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs><cellXfs count=\"{}\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/><xf numFmtId=\"0\" fontId=\"1\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyFont=\"1\"/>{xfs}</cellXfs><cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles></styleSheet>",
        2 + formats.len()
    )
}

/// Renders the workbook (an empty `Tables` sheet when there is nothing to tabulate).
pub fn render_xlsx(doc: &OcrDocument, opts: &RenderOptions) -> Vec<u8> {
    render_sheets(&sheets(doc, opts))
}

/// Render caller-shaped sheets using the same escaping and workbook writer.
pub fn render_sheets(sheets: &[Sheet]) -> Vec<u8> {
    let empty;
    let sheets = if sheets.is_empty() {
        empty = [Sheet {
            name: "Tables".into(),
            rows: vec![],
            merges: vec![],
            header_rows: 0,
        }];
        &empty[..]
    } else {
        sheets
    };
    let sheets: Vec<Cow<'_, Sheet>> = sheets
        .iter()
        .map(|sheet| fit_sheet(sheet, MAX_ROWS, MAX_COLS))
        .collect();
    let names = sheet_names(&sheets);
    let entries: String = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            format!(
                "<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
                xml_escape(name, true),
                i + 1,
                i + 1
            )
        })
        .collect();
    let workbook = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>{entries}</sheets></workbook>"
    );
    let formats = number_formats(&sheets);
    let styles = styles_xml(&formats);
    let mut rels = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
    );
    let mut types = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>",
    );
    for i in 1..=sheets.len() {
        rels.push_str(&format!("<Relationship Id=\"rId{i}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{i}.xml\"/>"));
        types.push_str(&format!("<Override PartName=\"/xl/worksheets/sheet{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"));
    }
    rels.push_str(&format!("<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/></Relationships>", sheets.len() + 1));
    types.push_str("</Types>");
    let root_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>";
    let parts: Vec<(String, String)> = sheets
        .iter()
        .enumerate()
        .map(|(i, s)| {
            (
                format!("xl/worksheets/sheet{}.xml", i + 1),
                sheet_xml(s, &formats),
            )
        })
        .collect();
    let mut members: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", types.as_bytes()),
        ("_rels/.rels", root_rels.as_bytes()),
        ("xl/workbook.xml", workbook.as_bytes()),
        ("xl/_rels/workbook.xml.rels", rels.as_bytes()),
        ("xl/styles.xml", styles.as_bytes()),
    ];
    members.extend(parts.iter().map(|(n, x)| (n.as_str(), x.as_bytes())));
    zip(&members)
}

/// CSV text in the excel dialect (minimal quoting, CRLF rows), with the
/// injection guard on text cells and a UTF-8 BOM so Excel reads it as UTF-8.
/// Quoting follows Python's `csv.writer` as the tools worker's `csv_text`.
/// Numbers and dates are written as shown (separators, currency, date
/// style) and never guarded.
pub fn csv_bytes(rows: &[Vec<Cell>], header_rows: usize) -> Vec<u8> {
    let mut out = String::from("\u{FEFF}");
    for (r, row) in rows.iter().enumerate() {
        if let [only] = row.as_slice()
            && only.shown().is_empty()
        {
            out.push_str("\"\"");
        } else {
            let cells: Vec<String> = row
                .iter()
                .map(|cell| {
                    let text = match cell {
                        Cell::Text(t) if r >= header_rows && numeric(t).is_some() => {
                            t.as_str().into()
                        }
                        Cell::Number { shown, .. } | Cell::Date { shown, .. } => {
                            shown.as_str().into()
                        }
                        other => guard_cell(other.shown()),
                    };
                    if text.contains([',', '"', '\n', '\r']) {
                        format!("\"{}\"", text.replace('"', "\"\""))
                    } else {
                        text.into_owned()
                    }
                })
                .collect();
            out.push_str(&cells.join(","));
        }
        out.push_str("\r\n");
    }
    out.into_bytes()
}

/// The CSV artifact: one file, or a ZIP when there is more than one.
pub struct CsvArtifact {
    pub file_name: String,
    pub media_type: &'static str,
    pub bytes: Vec<u8>,
}

/// Renders the CSV output: `summary.csv`, `line-items.csv`,
/// `table-001-page-1.csv`, …; zipped as `{base}-csv.zip` when there is more
/// than one.
pub fn render_csv(doc: &OcrDocument, base: &str, opts: &RenderOptions) -> CsvArtifact {
    let mut table = 0;
    let files: Vec<(String, Vec<u8>)> = sheets(doc, opts)
        .into_iter()
        .map(|s| {
            let name = match s.name.as_str() {
                crate::shape::SUMMARY => "summary.csv".to_owned(),
                crate::shape::LINE_ITEMS => "line-items.csv".to_owned(),
                other => {
                    table += 1;
                    let page = other
                        .trim_start_matches('P')
                        .split('-')
                        .next()
                        .unwrap_or("0");
                    format!("table-{table:03}-page-{page}.csv")
                }
            };
            (name, csv_bytes(&s.rows, s.header_rows))
        })
        .collect();
    match files.len() {
        0 => CsvArtifact {
            file_name: format!("{base}.csv"),
            media_type: "text/csv; charset=utf-8",
            bytes: "\u{FEFF}".into(),
        },
        1 => {
            let (_, bytes) = files.into_iter().next().expect("one file");
            CsvArtifact {
                file_name: format!("{base}.csv"),
                media_type: "text/csv; charset=utf-8",
                bytes,
            }
        }
        _ => {
            let members: Vec<(&str, &[u8])> = files
                .iter()
                .map(|(n, b)| (n.as_str(), b.as_slice()))
                .collect();
            CsvArtifact {
                file_name: format!("{base}-csv.zip"),
                media_type: "application/zip",
                bytes: zip(&members),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;
    use crate::util::tests::zip_members;

    fn sheet_doc(members: &[(String, Vec<u8>)], name: &str) -> String {
        String::from_utf8(members.iter().find(|(n, _)| n == name).unwrap().1.clone()).unwrap()
    }

    fn opts() -> RenderOptions {
        RenderOptions::default()
    }

    #[test]
    fn workbook_has_required_parts_typed_cells_and_frozen_headers() {
        let doc = fixture::document();
        let bytes = render_xlsx(&doc, &opts());
        let members = zip_members(&bytes);
        let names: Vec<&str> = members.iter().map(|(n, _)| n.as_str()).collect();
        for part in [
            "[Content_Types].xml",
            "_rels/.rels",
            "xl/workbook.xml",
            "xl/_rels/workbook.xml.rels",
            "xl/styles.xml",
            "xl/worksheets/sheet1.xml",
            "xl/worksheets/sheet3.xml",
        ] {
            assert!(names.contains(&part), "missing {part}");
        }
        for (name, data) in &members {
            roxmltree::Document::parse(std::str::from_utf8(data).unwrap())
                .unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        let workbook = sheet_doc(&members, "xl/workbook.xml");
        let order = ["name=\"Summary\"", "name=\"Line items\"", "name=\"P1-T1\""]
            .map(|n| workbook.find(n).unwrap_or_else(|| panic!("{n}")));
        assert!(
            order.windows(2).all(|w| w[0] < w[1]),
            "Summary, Line items, then tables"
        );
        let table = sheet_doc(&members, "xl/worksheets/sheet3.xml");
        assert!(
            table.contains("<c r=\"B2\"><v>100</v></c>"),
            "numbers are typed"
        );
        assert!(table.contains("<c r=\"C3\"><v>11800.00</v></c>"));
        assert!(table.contains("<mergeCell ref=\"A3:B3\"/>"));
        assert!(table.contains("state=\"frozen\""));
        assert!(table.contains(
            "<c r=\"A1\" t=\"inlineStr\" s=\"1\"><is><t xml:space=\"preserve\">Item</t>"
        ));
        let summary = sheet_doc(&members, "xl/worksheets/sheet1.xml");
        assert!(
            summary.contains("<t xml:space=\"preserve\">'=1+2</t>"),
            "formula-like text is guarded"
        );
        assert!(
            summary.contains("<t xml:space=\"preserve\">007</t>"),
            "leading-zero IDs stay text"
        );
        assert!(summary.contains("<c r=\"D2\"><v>11800.00</v></c>"));
        assert!(
            summary.contains("<c r=\"A2\"><v>1</v></c>"),
            "one row per document"
        );
        let items = sheet_doc(&members, "xl/worksheets/sheet2.xml");
        assert!(items.contains("Steel bracket") && items.contains("<v>10000.00</v>"));
        // Without dates or shaped numbers there are no number formats.
        assert!(!sheet_doc(&members, "xl/styles.xml").contains("numFmts"));
        assert_eq!(render_xlsx(&doc, &opts()), bytes);
    }

    /// The text of every inline-string cell of a sheet part.
    fn cell_texts(xml: &str) -> Vec<String> {
        roxmltree::Document::parse(xml)
            .unwrap()
            .descendants()
            .filter(|n| n.has_tag_name("t"))
            .map(|n| n.text().unwrap_or("").to_owned())
            .collect()
    }

    #[test]
    fn an_overlong_cell_is_cut_with_a_marker_and_kept_whole_in_json() {
        let mut doc = fixture::document();
        // Over the limit in UTF-16 units, with astral characters (two units
        // each) so a count of chars or bytes would land wrong.
        let long = format!("={}", "𠀋ab".repeat(9_000));
        assert!(long.encode_utf16().count() > MAX_CELL_CHARS);
        doc.pages[0].tables[0].cells[3].text = long.clone();
        let members = zip_members(&render_xlsx(&doc, &opts()));
        let table = sheet_doc(&members, "xl/worksheets/sheet3.xml");
        let cut = cell_texts(&table)
            .into_iter()
            .find(|t| t.starts_with("'="))
            .expect("the long cell, guarded");
        assert!(
            cut.encode_utf16().count() <= MAX_CELL_CHARS,
            "{} UTF-16 units",
            cut.encode_utf16().count()
        );
        assert!(cut.ends_with(CELL_CUT), "a visible marker");
        assert!(long.starts_with(&cut[1..cut.len() - CELL_CUT.len()]));
        let json = String::from_utf8(crate::canonical::render(&doc)).unwrap();
        assert!(json.contains(&long), "the JSON output keeps the whole text");
        // Text at the limit is left alone.
        let exact = "x".repeat(MAX_CELL_CHARS - 1);
        assert_eq!(fit_cell(&exact), exact);
    }

    #[test]
    fn a_sheet_past_excels_rows_or_columns_is_cut_with_marker_rows_and_cells() {
        let sheet = Sheet {
            name: "Big".into(),
            rows: (0..6)
                .map(|r| (0..5).map(|c| Cell::Text(format!("{r}:{c}"))).collect())
                .collect(),
            merges: vec![(0, 0, 0, 1), (1, 2, 1, 4), (4, 0, 5, 0)],
            header_rows: 1,
        };
        let fitted = fit_sheet(&sheet, 4, 3);
        assert_eq!(fitted.rows.len(), 4);
        assert!(fitted.rows.iter().all(|row| row.len() <= 3));
        assert_eq!(fitted.rows[0][..2], sheet.rows[0][..2]);
        assert_eq!(
            fitted.rows[0][2].shown(),
            "[truncated: 3 more columns; the full data is in the JSON output]"
        );
        assert_eq!(
            fitted.rows[3],
            vec![Cell::Plain(
                "[truncated: 3 more rows; the full data is in the JSON output]".into()
            )]
        );
        assert_eq!(fitted.merges, vec![(0, 0, 0, 1)], "merges past the cut go");
        assert!(matches!(fit_sheet(&sheet, 6, 5), Cow::Borrowed(_)));
        // The workbook applies Excel's own limits.
        assert_eq!((MAX_ROWS, MAX_COLS), (1_048_576, 16_384));
    }

    #[test]
    fn dates_are_date_cells_with_a_number_format() {
        let mut doc = fixture::document();
        doc.documents[0].fields.insert(
            "invoice_date".into(),
            serde_json::json!({"value": "2024-03-14"}),
        );
        let members = zip_members(&render_xlsx(&doc, &opts()));
        let summary = sheet_doc(&members, "xl/worksheets/sheet1.xml");
        assert!(
            summary.contains("<c r=\"G2\" s=\"2\"><v>45365</v></c>"),
            "{summary}"
        );
        let styles = sheet_doc(&members, "xl/styles.xml");
        assert!(styles.contains(
            "<numFmts count=\"1\"><numFmt numFmtId=\"164\" formatCode=\"yyyy\\-mm\\-dd\"/></numFmts>"
        ));
        assert!(styles.contains("<cellXfs count=\"3\">"));
        assert!(styles.contains("<xf numFmtId=\"164\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\"/>"));
        let csv = render_csv(&doc, "r", &opts());
        let members = zip_members(&csv.bytes);
        let summary = String::from_utf8(members[0].1.clone()).unwrap();
        assert!(summary.ends_with(",2024-03-14\r\n"), "{summary}");
    }

    #[test]
    fn csv_has_bom_guard_and_one_file_per_sheet() {
        let doc = fixture::document();
        let csv = render_csv(&doc, "result", &opts());
        assert_eq!(csv.file_name, "result-csv.zip");
        assert_eq!(csv.media_type, "application/zip");
        let members = zip_members(&csv.bytes);
        let names: Vec<&str> = members.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["summary.csv", "line-items.csv", "table-001-page-1.csv"]
        );
        let table = String::from_utf8(members[2].1.clone()).unwrap();
        assert_eq!(
            table,
            "\u{FEFF}Item,Qty,Amount\r\nBracket,100,10000.00\r\nSubtotal,,11800.00\r\n"
        );
        let summary = String::from_utf8(members[0].1.clone()).unwrap();
        assert_eq!(
            summary,
            "\u{FEFF}Document,Type,invoice_number,total,note,po_number\r\n1,invoice,INV-2041,11800.00,'=1+2,007\r\n"
        );
    }

    #[test]
    fn csv_guard_leaves_numbers_alone_and_quotes_like_python() {
        let rows: Vec<Vec<Cell>> = vec![
            vec!["h".into()],
            vec![
                "-5".into(),
                "-x".into(),
                "@a".into(),
                "a,b".into(),
                "say \"hi\"".into(),
                "+1".into(),
                "\tx".into(),
                Cell::Plain("-5".into()),
                Cell::Number {
                    value: "-1234.5".into(),
                    shown: "-1.234,5".into(),
                    format: None,
                },
            ],
            vec!["".into()],
        ];
        let text = String::from_utf8(csv_bytes(&rows, 1)).unwrap();
        assert_eq!(
            text,
            "\u{FEFF}h\r\n-5,'-x,'@a,\"a,b\",\"say \"\"hi\"\"\",'+1,'\tx,'-5,\"-1.234,5\"\r\n\"\"\r\n"
        );
    }

    #[test]
    fn a_single_table_is_a_plain_csv() {
        let mut doc = fixture::document();
        doc.documents.clear();
        let csv = render_csv(&doc, "scan", &opts());
        assert_eq!(csv.file_name, "scan.csv");
        assert!(csv.bytes.starts_with("\u{FEFF}Item".as_bytes()));
        doc.pages.iter_mut().for_each(|p| p.tables.clear());
        let empty = render_csv(&doc, "scan", &opts());
        assert_eq!(empty.bytes, "\u{FEFF}".as_bytes());
        let xlsx = zip_members(&render_xlsx(&doc, &opts()));
        assert!(sheet_doc(&xlsx, "xl/workbook.xml").contains("name=\"Tables\""));
    }
}
