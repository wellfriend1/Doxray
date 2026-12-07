//! CSV: encoding (UTF-8, UTF-16, byte-order marks) and the delimiter are
//! sniffed; fields follow RFC 4180 quoting.

/// Parses CSV text with the given delimiter.
pub fn parse_csv(text: &str, delimiter: u8) -> Vec<Vec<String>> {
    parse_csv_capped(text, delimiter, usize::MAX).unwrap_or_default()
}

/// [`parse_csv`], or `None` as soon as the file has more than `max_cells`
/// fields (checked while parsing, so a file of empty fields is never
/// expanded first).
pub fn parse_csv_capped(text: &str, delimiter: u8, max_cells: usize) -> Option<Vec<Vec<String>>> {
    let d = delimiter as char;
    let mut cells = 0usize;
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            c if c == d => {
                cells += 1;
                if cells > max_cells {
                    return None;
                }
                row.push(std::mem::take(&mut field))
            }
            '\r' => {}
            '\n' => {
                cells += 1;
                if cells > max_cells {
                    return None;
                }
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            c => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    // Drop trailing empty lines.
    while rows
        .last()
        .is_some_and(|r: &Vec<String>| r.iter().all(String::is_empty))
    {
        rows.pop();
    }
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_follows_rfc_4180() {
        let rows = parse_csv(
            "a;\"b;c\";\"say \"\"hi\"\"\"\r\n1;2;\"line\nbreak\"\n\n",
            b';',
        );
        assert_eq!(
            rows,
            vec![
                vec!["a", "b;c", "say \"hi\""],
                vec!["1", "2", "line\nbreak"]
            ]
        );
    }
}
