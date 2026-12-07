//! Clean Markdown (architecture §8.1/§8.3, without box comments): `#` for
//! titles, `##` for section headers, `-`/`1.` lists, pipe tables, `[x]` /
//! `[ ]` for checkboxes and `[signature]`, `[stamp: …]`, `[logo: …]`,
//! `[image: …]` marks. Extract jobs start with a fields table per document.
//! Pages are separated by a thematic break.

use ocr_core::{BlockKind, OcrDocument, Page};

use crate::RenderOptions;
use crate::layout::{
    Item, Marks, field_text, grid, line_item_columns, list_items, list_marker, marks, page_items,
    with_marks,
};

const ON: &str = "[x]";
const OFF: &str = "[ ]";

/// U+2060 WORD JOINER: invisible, never a line break, not whitespace and
/// not a character any GFM autolink rule accepts.
const JOINER: char = '\u{2060}';

/// Breaks the GitHub Flavored Markdown autolinks of plain text (the
/// "Autolinks (extension)" rules): an `http://`, `https://` or `ftp://` URL
/// (any `scheme://`), a `www.` domain and an e-mail address
/// (`local@domain`, which also covers `mailto:` and `xmpp:`). A GFM viewer
/// links these without any Markdown syntax, so recognized text would turn
/// into live links. A [`JOINER`] goes between the scheme and its `:`, after
/// `www` and before `@`, where every one of those rules needs the two
/// characters adjacent: the text reads the same and links nowhere.
/// A backslash escape is not enough: a viewer that looks for these links
/// in the parsed text, after escapes are removed (mdast-based ones such as
/// remark-gfm), can still find them.
fn defuse_autolinks(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let local = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+');
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|p| chars[p]);
        let next = chars.get(i + 1).copied();
        let scheme = c == ':'
            && prev.is_some_and(|p| p.is_ascii_alphabetic())
            && chars.get(i + 1..i + 3) == Some(&['/', '/']);
        let email = c == '@'
            && prev.is_some_and(local)
            && next.is_some_and(|n| n.is_ascii_alphanumeric() || matches!(n, '-' | '_'));
        let www = c == '.'
            && i >= 3
            && chars[i - 3..i].iter().all(|w| w.eq_ignore_ascii_case(&'w'))
            && (i == 3 || !chars[i - 4].is_alphanumeric());
        if scheme || email || www {
            out.push(JOINER);
        }
        out.push(c);
    }
    out
}

/// Escapes what would turn a line of document text into Markdown syntax.
/// Recognized text never becomes live: `[`/`]` are escaped so no link,
/// image (`![](…)`), reference or link definition forms, `<` so no
/// autolink (`<https://…>`) or raw HTML does, and bare URLs, `www.`
/// domains and e-mail addresses are defused ([`defuse_autolinks`]).
fn escape_line(text: &str) -> String {
    let mut out = defuse_autolinks(text)
        .replace('\\', "\\\\")
        .replace('<', "\\<")
        .replace('[', "\\[")
        .replace(']', "\\]")
        .replace('`', "\\`");
    let t = out.trim_start();
    let start = out.len() - t.len();
    let needs = t.starts_with(['#', '>', '=', '|', '~'])
        || ["- ", "+ ", "* ", "---", "***", "___"]
            .iter()
            .any(|p| t.starts_with(p))
        || t == "-"
        || t == "+"
        || t == "*";
    if needs {
        out.insert(start, '\\');
    } else if let Some((true, _, _)) = list_marker(t) {
        let digits = t.bytes().take_while(u8::is_ascii_digit).count();
        out.insert(start + digits, '\\');
    }
    out
}

fn escape_cell(text: &str) -> String {
    defuse_autolinks(text)
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('<', "\\<")
        .replace('[', "\\[")
        .replace(']', "\\]")
        .replace(['\n', '\r', '\t'], " ")
        .trim()
        .to_owned()
}

fn pipe_row(cells: &[String]) -> String {
    format!("| {} |", cells.join(" | "))
}

fn pipe_table(header: &[String], rows: &[Vec<String>]) -> String {
    let mut lines = vec![
        pipe_row(header),
        format!("|{}|", vec![" --- "; header.len()].join("|")),
    ];
    lines.extend(rows.iter().map(|r| pipe_row(r)));
    lines.join("\n")
}

fn table_md(page: &Page, t: usize, marks: &Marks) -> String {
    let table = &page.tables[t];
    let g = grid(table);
    if g.rows == 0 || g.cols == 0 {
        return String::new();
    }
    let rows: Vec<Vec<String>> = (0..g.rows)
        .map(|r| {
            (0..g.cols)
                .map(|c| {
                    let origin = g.owner[r][c].filter(|&i| {
                        table.cells[i].row as usize == r && table.cells[i].col as usize == c
                    });
                    let text = escape_cell(&g.text[r][c]);
                    match origin {
                        Some(i) => with_marks(&text, marks.cells.get(&(t, i)), ON, OFF),
                        None => text,
                    }
                })
                .collect()
        })
        .collect();
    pipe_table(&rows[0], &rows[1..])
}

fn mark_label(kind: BlockKind, label: Option<&str>) -> Option<String> {
    let with = |name: &str| match label.filter(|l| !l.trim().is_empty()) {
        Some(l) => format!("[{name}: {}]", escape_cell(l)),
        None => format!("[{name}]"),
    };
    match kind {
        BlockKind::Figure => Some(with("image")),
        BlockKind::Stamp => Some(with("stamp")),
        BlockKind::Logo => Some(with("logo")),
        BlockKind::Signature => Some("[signature]".into()),
        _ => None,
    }
}

/// One page's Markdown, without a trailing newline.
pub fn page_markdown(page: &Page, options: &RenderOptions) -> String {
    let marks = marks(page);
    let mut parts: Vec<String> = Vec::new();
    for item in page_items(page, options.include_headers_footers) {
        let (index, table) = match item {
            Item::Table(t) => (None, Some(t)),
            Item::Block { index, table } => (Some(index), table),
        };
        if let Some(t) = table {
            parts.push(table_md(page, t, &marks));
            continue;
        }
        let bi = index.expect("a block");
        let block = &page.blocks[bi];
        let line_md = |pi: usize, li: usize, text: &str| {
            with_marks(&escape_line(text), marks.lines.get(&(bi, pi, li)), ON, OFF)
        };
        let paragraphs: Vec<Vec<String>> = block
            .paragraphs
            .iter()
            .enumerate()
            .map(|(pi, p)| {
                p.lines
                    .iter()
                    .enumerate()
                    .map(|(li, l)| (li, crate::layout::line_text(l)))
                    .filter(|(_, t)| !t.is_empty())
                    .map(|(li, t)| line_md(pi, li, &t))
                    .collect::<Vec<_>>()
            })
            .filter(|p| !p.is_empty())
            .collect();
        if paragraphs.is_empty() {
            if let Some(m) = mark_label(block.kind, block.label.as_deref()) {
                parts.push(m);
            }
            continue;
        }
        let joined = |sep: &str| paragraphs.iter().map(|p| p.join(sep)).collect::<Vec<_>>();
        match block.kind {
            BlockKind::Title => parts.push(format!("# {}", joined(" ").join(" "))),
            BlockKind::SectionHeader => parts.push(format!("## {}", joined(" ").join(" "))),
            BlockKind::List => {
                let items = list_items(block, |pi, li, text| {
                    with_marks(&escape_line(text), marks.lines.get(&(bi, pi, li)), ON, OFF)
                });
                let mut counter = 0;
                let lines: Vec<String> = items
                    .iter()
                    .map(|item| {
                        if item.ordered {
                            counter = item.number.unwrap_or(counter + 1);
                            format!("{counter}. {}", item.text)
                        } else {
                            format!("- {}", item.text)
                        }
                    })
                    .collect();
                parts.push(lines.join("\n"));
            }
            BlockKind::Stamp | BlockKind::Logo | BlockKind::Figure => {
                let name = match block.kind {
                    BlockKind::Stamp => "stamp",
                    BlockKind::Logo => "logo",
                    _ => "image",
                };
                parts.push(format!("[{name}: {}]", joined(" ").join(" ")));
            }
            _ => parts.push(joined("\n").join("\n\n")),
        }
    }
    if !marks.loose.is_empty() {
        parts.push(
            marks
                .loose
                .iter()
                .map(|&s| format!("- {}", if s { ON } else { OFF }))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    parts.retain(|p| !p.is_empty());
    parts.join("\n\n")
}

/// Extract fields and line items as Markdown tables, one section per document.
fn documents_md(doc: &OcrDocument) -> Vec<String> {
    let mut out = Vec::new();
    for (i, d) in doc.documents.iter().enumerate() {
        let pages = d
            .pages
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let mut part = format!(
            "**Document {}: {}** (pages {pages})",
            i + 1,
            escape_cell(&d.doc_type)
        );
        let rows: Vec<Vec<String>> = d
            .fields
            .iter()
            .map(|(k, v)| vec![escape_cell(k), escape_cell(&field_text(v))])
            .collect();
        if !rows.is_empty() {
            part.push_str("\n\n");
            part.push_str(&pipe_table(&["Field".into(), "Value".into()], &rows));
        }
        let cols = line_item_columns(&d.line_items);
        if !cols.is_empty() {
            let rows: Vec<Vec<String>> = d
                .line_items
                .iter()
                .map(|item| {
                    cols.iter()
                        .map(|c| escape_cell(&item.get(c).map(field_text).unwrap_or_default()))
                        .collect()
                })
                .collect();
            part.push_str("\n\n");
            part.push_str(&pipe_table(
                &cols.iter().map(|c| escape_cell(c)).collect::<Vec<_>>(),
                &rows,
            ));
        }
        out.push(part);
    }
    out
}

/// The whole document as Markdown ending in a newline.
pub fn render(doc: &OcrDocument, options: &RenderOptions) -> String {
    let mut sections = documents_md(doc);
    sections.extend(
        doc.pages
            .iter()
            .map(|p| page_markdown(p, options))
            .filter(|p| !p.is_empty()),
    );
    let mut out = sections.join("\n\n---\n\n");
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    #[test]
    fn golden_markdown() {
        let doc = fixture::document();
        let md = render(&doc, &RenderOptions::default());
        let expected = "\
**Document 1: invoice** (pages 1)

| Field | Value |
| --- | --- |
| invoice_number | INV-2041 |
| total | 11800.00 |
| note | =1+2 |
| po_number | 007 |

| description | qty | amount |
| --- | --- | --- |
| Steel bracket | 100 | 10000.00 |

---

ACME Corp

# TAX INVOICE

## Bill to

Steel & bolts \\<supplier>

\\#1 Thank you

Invoice No: INV-2041

- Brackets
- Bolts

| Item | Qty | Amount |
| --- | --- | --- |
| Bracket | 100 | 10000.00 |
| Subtotal |  | 11800.00 |

[x] Paid
[ ] Pending

Approved

[signature]

[stamp: PAID]

Page 1

---

Hello world

नमस्ते दुनिया

مرحبا بالعالم

東京 都庁 𠀋
";
        assert_eq!(md, expected);
        assert!(!md.contains("<!--"), "no box comments");
    }

    #[test]
    fn escapes_markdown_syntax_at_line_start() {
        assert_eq!(escape_line("# not a heading"), "\\# not a heading");
        assert_eq!(escape_line("1. not a list"), "1\\. not a list");
        assert_eq!(escape_line("- dash"), "\\- dash");
        assert_eq!(escape_line("-5.00"), "-5.00");
        assert_eq!(escape_line("plain"), "plain");
        assert_eq!(escape_cell("a|b\nc"), "a\\|b c");
    }

    /// Links, images, autolinks and HTML in recognized text render as text.
    #[test]
    fn recognized_links_images_and_html_are_never_live() {
        for (raw, escaped) in [
            (
                "[click](https://evil.example)",
                "\\[click\\](https://evil.example)",
            ),
            (
                "see ![](https://evil.example/t.png)",
                "see !\\[\\](https://evil.example/t.png)",
            ),
            ("<https://evil.example>", "\\<https://evil.example>"),
            (
                "<img src=x onerror=alert(1)>",
                "\\<img src=x onerror=alert(1)>",
            ),
            (
                "[ref]: https://evil.example",
                "\\[ref\\]: https://evil.example",
            ),
            ("[a][ref]", "\\[a\\]\\[ref\\]"),
        ] {
            // The bare URL left in the text is defused too (see
            // `bare_urls_www_domains_and_email_addresses_are_not_autolinked`).
            let escaped = escaped.replace("https://", "https\u{2060}://");
            assert_eq!(escape_line(raw), escaped, "{raw}");
            assert_eq!(escape_cell(raw), escaped, "cell {raw}");
        }
        // A label cannot close the renderer's own mark and open a link.
        assert_eq!(
            mark_label(BlockKind::Stamp, Some("PAID](https://evil.example)")).unwrap(),
            "[stamp: PAID\\](https\u{2060}://evil.example)]"
        );
        // Through a whole render: no `[` or `<` of the text is left unescaped.
        let mut doc = fixture::document();
        let line = &mut doc.pages[0].blocks[0].paragraphs[0].lines[0];
        line.words.truncate(1);
        line.words[0].text = "[x](javascript:alert(1)) <b>bold</b>".into();
        let md = render(&doc, &RenderOptions::default());
        assert!(
            md.contains("\\[x\\](javascript:alert(1)) \\<b>bold\\</b>"),
            "{md}"
        );
    }

    /// GFM links bare URLs, `www.` domains and e-mail addresses with no
    /// Markdown syntax at all (the "Autolinks (extension)" rules); recognized
    /// text keeps every character but links nowhere.
    #[test]
    fn bare_urls_www_domains_and_email_addresses_are_not_autolinked() {
        let j = JOINER;
        for (raw, defused) in [
            (
                "see https://evil.example/x?a=1 now",
                format!("see https{j}://evil.example/x?a=1 now"),
            ),
            ("http://evil.example", format!("http{j}://evil.example")),
            ("HTTPS://EVIL.EXAMPLE", format!("HTTPS{j}://EVIL.EXAMPLE")),
            ("ftp://files.example/a", format!("ftp{j}://files.example/a")),
            (
                "visit www.evil.example today",
                format!("visit www{j}.evil.example today"),
            ),
            ("(WWW.evil.example)", format!("(WWW{j}.evil.example)")),
            ("_www.evil.example_", format!("_www{j}.evil.example_")),
            (
                "https://www.evil.example",
                format!("https{j}://www{j}.evil.example"),
            ),
            (
                "mail foo.bar+baz@evil.example please",
                format!("mail foo.bar+baz{j}@evil.example please"),
            ),
            (
                "mailto:foo@evil.example",
                format!("mailto:foo{j}@evil.example"),
            ),
            (
                "xmpp:foo@evil.example/txt",
                format!("xmpp:foo{j}@evil.example/txt"),
            ),
        ] {
            assert_eq!(escape_line(raw), defused, "{raw}");
            assert_eq!(escape_cell(raw), defused, "cell {raw}");
            assert_eq!(defused.replace(j, ""), raw, "the text reads the same");
        }
        // Text that no autolink rule matches is left exactly as it was.
        for plain in [
            "10:30 a:b C:\\\\x",
            "awww.example 1www.example",
            "@handle and a @ b",
            "e.g. the www folder",
            "Total: 11800.00",
        ] {
            assert_eq!(defuse_autolinks(plain), plain, "{plain}");
        }
        // Through a whole render, a cell and a mark label too.
        let mut doc = fixture::document();
        let line = &mut doc.pages[0].blocks[0].paragraphs[0].lines[0];
        line.words.truncate(1);
        line.words[0].text = "pay at https://evil.example or a@evil.example".into();
        doc.pages[0].tables[0].cells[0].text = "www.evil.example".into();
        let md = render(&doc, &RenderOptions::default());
        assert!(
            md.contains(&format!(
                "pay at https{j}://evil.example or a{j}@evil.example"
            )),
            "{md}"
        );
        assert!(md.contains(&format!("www{j}.evil.example")), "{md}");
        assert!(!md.contains("https://") && !md.contains("www.evil"), "{md}");
        assert_eq!(
            mark_label(BlockKind::Stamp, Some("https://evil.example")).unwrap(),
            format!("[stamp: https{j}://evil.example]")
        );
    }
}
