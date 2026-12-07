//! QF-9272: the CSV cells and rows of customer exports (the Team audit log
//! export and the personal activity export), moved here from wf-orgs so both
//! share one formula-safe writer.

/// One CSV cell: quoted, inner quotes doubled, and a leading `=`, `+`, `-`,
/// `@`, tab or carriage return neutralised so a spreadsheet never runs it as
/// a formula.
pub fn csv_cell(value: &str) -> String {
    let flat: String = value
        .chars()
        .map(|c| if c == '\n' { ' ' } else { c })
        .collect();
    let safe = if flat.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{flat}")
    } else {
        flat
    };
    format!("\"{}\"", safe.replace('"', "\"\""))
}

/// One CSV line of `cells`, ending in CRLF.
pub fn csv_row(cells: &[&str]) -> String {
    let mut line = cells
        .iter()
        .map(|cell| csv_cell(cell))
        .collect::<Vec<_>>()
        .join(",");
    line.push_str("\r\n");
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_export_cells_never_run_as_formulas() {
        assert_eq!(csv_cell("plain"), "\"plain\"");
        assert_eq!(csv_cell("=1+1"), "\"'=1+1\"");
        assert_eq!(csv_row(&["a", "b"]), "\"a\",\"b\"\r\n");
    }
}
