//! Read-only BIFF spreadsheet adapter. On Linux the native reader process is
//! memory- and CPU-limited because a small workbook can declare a sparse range.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::RunError;
use crate::adapters::Document;
use crate::contracts::{Finding, Locator, Receipt};
use crate::store::Result;

pub(crate) const MAX_BYTES: u64 = 4 << 20;
const MAX_BLOCKS: usize = 4096;
const MAX_TEXT: usize = 2 << 20;

#[derive(Deserialize, Serialize)]
pub struct Cell {
    sheet: String,
    row: u32,
    column: u32,
    cached_formula: bool,
    value_kind: String,
    value: String,
}

#[derive(Deserialize, Serialize)]
pub struct Cells {
    cells: Vec<Cell>,
    capped: bool,
}

pub(crate) fn observe_cells(observed: Cells, receipt: &Receipt) -> Document {
    let mut result = Document::default();
    for cell in observed.cells {
        let locator = Locator::LegacySpreadsheetCell {
            sheet: cell.sheet,
            row: cell.row,
            column: cell.column,
            cached_formula: cell.cached_formula,
            value_kind: cell.value_kind,
        };
        if result
            .observations
            .push(receipt, cell.value, locator)
            .is_none()
        {
            break;
        }
    }
    result.observations.pending = true;
    result.observations.findings.push(
        Finding::new("legacy_spreadsheet_review_required", "Value observations may normalize numeric and date display; formulas are not evaluated.").at(Locator::Source),
    );
    if observed.capped {
        result.observations.findings.push(
            Finding::new(
                "legacy_spreadsheet_limit",
                "Workbook evidence was truncated by the native reader",
            )
            .at(Locator::Source),
        );
    }
    result
}

pub fn read_biff(path: &Path) -> Result<Cells> {
    let file = std::fs::File::open(path)?;
    if file.metadata()?.len() > MAX_BYTES {
        return Err(RunError::Invalid(
            "legacy spreadsheet input is too large".into(),
        ));
    }
    read_workbook(std::io::BufReader::new(file))
}

pub(crate) fn read_workbook(reader: impl std::io::Read + std::io::Seek) -> Result<Cells> {
    use calamine::{Data, Reader, Xls};
    let mut workbook = Xls::new(reader).map_err(|error| RunError::Invalid(error.to_string()))?;
    let mut out = Cells {
        cells: Vec::new(),
        capped: false,
    };
    let mut bytes = 0_usize;
    for (index, sheet) in workbook.sheet_names().into_iter().enumerate() {
        if index >= 64 {
            out.capped = true;
            break;
        }
        let values = workbook
            .worksheet_range(&sheet)
            .map_err(|error| RunError::Invalid(error.to_string()))?;
        let formulas = workbook
            .worksheet_formula(&sheet)
            .map_err(|error| RunError::Invalid(error.to_string()))?;
        let (y, x) = values.start().unwrap_or_default();
        for (row, column, cell) in values.used_cells() {
            let value_kind = match cell {
                Data::Empty => continue,
                Data::String(_) => "text",
                Data::Float(_) | Data::Int(_) => "number",
                Data::Bool(_) => "boolean",
                Data::DateTime(_) | Data::DateTimeIso(_) | Data::DurationIso(_) => "date_or_time",
                Data::Error(_) => "cell_error",
            };
            let value = cell.to_string();
            if value.is_empty() {
                continue;
            }
            if value.len() > crate::adapters::MAX_BLOCK_BYTES
                || bytes + value.len() > MAX_TEXT
                || out.cells.len() >= MAX_BLOCKS
            {
                out.capped = true;
                return Ok(out);
            }
            let row = y + row as u32;
            let column = x + column as u32;
            let cached_formula = formulas
                .get_value((row, column))
                .is_some_and(|formula| !formula.is_empty());
            bytes += value.len();
            out.cells.push(Cell {
                sheet: sheet.clone(),
                row: row + 1,
                column: column + 1,
                cached_formula,
                value_kind: value_kind.into(),
                value,
            });
        }
    }
    Ok(out)
}
