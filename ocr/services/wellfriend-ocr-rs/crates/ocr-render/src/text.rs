//! Plain text (architecture §8.3): reading order, blocks separated by a blank
//! line, tables as tab-separated rows, a form feed (`\f`) between pages.
//! Running headers, footers and page numbers are kept unless
//! `include_headers_footers` is off. Picture-like blocks contribute nothing.

use ocr_core::{BlockKind, OcrDocument, Page};

use crate::RenderOptions;
use crate::layout::{Item, block_paragraphs, grid, page_items};

fn cell_text(text: &str) -> String {
    text.chars()
        .map(|c| {
            if matches!(c, '\t' | '\n' | '\r') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// A table as tab-separated rows.
pub fn table_tsv(table: &ocr_core::Table) -> String {
    grid(table)
        .text
        .iter()
        .map(|row| {
            row.iter()
                .map(|c| cell_text(c))
                .collect::<Vec<_>>()
                .join("\t")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One page's text, without a trailing newline.
pub fn page_text(page: &Page, options: &RenderOptions) -> String {
    let mut parts: Vec<String> = Vec::new();
    for item in page_items(page, options.include_headers_footers) {
        let part = match item {
            Item::Table(t) | Item::Block { table: Some(t), .. } => table_tsv(&page.tables[t]),
            Item::Block { index, table: None } => {
                let block = &page.blocks[index];
                if matches!(
                    block.kind,
                    BlockKind::Figure | BlockKind::Logo | BlockKind::Stamp | BlockKind::Signature
                ) && block.paragraphs.is_empty()
                {
                    continue;
                }
                block_paragraphs(block)
                    .iter()
                    .map(|p| p.join("\n"))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            }
        };
        if !part.is_empty() {
            parts.push(part);
        }
    }
    parts.join("\n\n")
}

/// The whole document: each non-empty page ends with a newline and pages are
/// separated by a form feed.
pub fn render(doc: &OcrDocument, options: &RenderOptions) -> String {
    doc.pages
        .iter()
        .map(|p| {
            let t = page_text(p, options);
            if t.is_empty() { t } else { t + "\n" }
        })
        .collect::<Vec<_>>()
        .join("\u{000C}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    #[test]
    fn golden_text() {
        let doc = fixture::document();
        let text = render(&doc, &RenderOptions::default());
        let expected = "ACME Corp\n\nTAX INVOICE\n\nBill to\n\nSteel & bolts <supplier>\n\n#1 Thank you\n\nInvoice No: INV-2041\n\n• Brackets\n• Bolts\n\nItem\tQty\tAmount\nBracket\t100\t10000.00\nSubtotal\t\t11800.00\n\nPaid\nPending\n\nApproved\n\nPage 1\n\u{c}Hello world\n\nनमस्ते दुनिया\n\nمرحبا بالعالم\n\n東京 都庁 𠀋\n\u{c}";
        assert_eq!(text, expected);
        assert_eq!(text.matches('\u{c}').count(), 2);
    }

    #[test]
    fn furniture_can_be_dropped() {
        let doc = fixture::document();
        let options = RenderOptions {
            include_headers_footers: false,
            ..RenderOptions::default()
        };
        let text = render(&doc, &options);
        assert!(text.starts_with("TAX INVOICE\n\n"));
        assert!(!text.contains("ACME") && !text.contains("Page 1"));
    }
}
