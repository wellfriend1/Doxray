//! The Page Markdown normalizer (architecture §8.1–8.2), run on every
//! region a model returns, so the result is identical whichever model ran:
//!
//! 1. strips what is not page content: code fences, preambles ("Here is the
//!    transcription:") and trailing notes;
//! 2. fixes table column counts: short rows are padded, overflow cells are
//!    merged into the last column, and `table_reshaped` is set;
//! 3. marks words hyphenated across line breaks (`inter-` / `national`): the
//!    joined form is used for text handed to Extract, while each printed
//!    line keeps its own words so every word keeps its own box;
//! 4. unifies whitespace and normalizes to NFC (digits, punctuation, ZWJ and
//!    ZWNJ are kept exactly);
//! 5. validates `<!-- box:x0,y0,x1,y1 -->` comments: clamped to 0–1,
//!    malformed or empty boxes dropped;
//! 6. parses into blocks (headings, paragraphs, list items, pipe tables,
//!    marks, header and footer zones) with checkbox marks, `[illegible]`
//!    and `[handwritten: …]` words recorded per line.
//!
//! Region ids come from the transcription's JSON envelope, so the
//! normalizer works on one region's Markdown at a time.

use ocr_core::BoxN;
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

pub const ILLEGIBLE: &str = "[illegible]";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkKind {
    Signature,
    Stamp,
    Logo,
    Image,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type", content = "level")]
pub enum MdKind {
    Heading(u8),
    Paragraph,
    List,
    Table,
    Mark(MarkKind),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Zone {
    #[default]
    Body,
    Header,
    Footer,
}

/// A checkbox mark placed before word `before` of its line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckMark {
    pub before: usize,
    pub checked: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MdLine {
    pub words: Vec<String>,
    /// Parallel to `words`: inside `[handwritten: …]`.
    pub handwritten: Vec<bool>,
    pub marks: Vec<CheckMark>,
    /// For table rows: each cell's word range `[start, end)`.
    pub cells: Vec<(usize, usize)>,
    /// The last word is hyphenated and continues on the next line.
    pub hyphen_continues: bool,
}

impl MdLine {
    pub fn text(&self) -> String {
        self.words.join(" ")
    }

    pub fn has_illegible(&self) -> bool {
        self.words.iter().any(|w| w == ILLEGIBLE)
    }

    pub fn from_text(text: &str) -> MdLine {
        let mut line = MdLine::default();
        tokenize(text, &mut line);
        line
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MdTable {
    pub rows: Vec<Vec<String>>,
    pub header_rows: usize,
    pub cols: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MdBlock {
    pub kind: MdKind,
    pub zone: Zone,
    pub lines: Vec<MdLine>,
    /// Text a mark carries (`[stamp: PAID]` → `PAID`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub box_hint: Option<BoxN>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<MdTable>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Normalized {
    pub blocks: Vec<MdBlock>,
    /// From a `<!-- lang: … -->` comment, when present.
    pub languages: Vec<String>,
    pub table_reshaped: bool,
    /// Something outside the page content was removed.
    pub stripped: bool,
}

impl Normalized {
    pub fn lines(&self) -> impl Iterator<Item = &MdLine> {
        self.blocks.iter().flat_map(|b| b.lines.iter())
    }

    pub fn word_count(&self) -> usize {
        self.lines().map(|l| l.words.len()).sum()
    }

    pub fn has_illegible(&self) -> bool {
        self.lines().any(MdLine::has_illegible)
    }

    /// Plain text: words by spaces, lines by newlines, blocks by blank lines.
    pub fn plain_text(&self) -> String {
        self.blocks
            .iter()
            .filter(|b| !b.lines.is_empty())
            .map(|b| {
                b.lines
                    .iter()
                    .map(MdLine::text)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// Unicode whitespace other than the zero-width joiners becomes a plain
/// space; the text is NFC.
fn clean_line(line: &str) -> String {
    let nfc: String = line.nfc().collect();
    nfc.chars()
        .map(|c| {
            if c != '\n' && c.is_whitespace() {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn is_fence(line: &str) -> bool {
    line.trim_start().starts_with("```")
}

fn is_preamble(line: &str) -> bool {
    let l = line.trim().to_lowercase();
    let opener = [
        "here is",
        "here's",
        "below is",
        "sure",
        "certainly",
        "the following is",
        "the transcription",
        "transcription:",
    ];
    l.ends_with(':') && opener.iter().any(|o| l.starts_with(o))
}

fn is_note(line: &str) -> bool {
    let l = line.trim().to_lowercase();
    l.starts_with("note:") || l.starts_with("(note") || l.starts_with("notes:")
}

/// Parses `x0,y0,x1,y1`; clamps to 0–1 and rejects malformed or empty boxes.
pub fn parse_box(spec: &str) -> Option<BoxN> {
    let v: Vec<f32> = spec
        .split(',')
        .map(|s| s.trim().parse::<f32>())
        .collect::<Result<_, _>>()
        .ok()?;
    if v.len() != 4 || v.iter().any(|x| !x.is_finite()) {
        return None;
    }
    let b = BoxN::new(v[0], v[1], v[2], v[3]);
    (b.width() > 0.0 && b.height() > 0.0).then_some(b)
}

/// Splits a line into words, recording checkbox marks, `[illegible]` and
/// `[handwritten: …]` words.
fn tokenize(text: &str, line: &mut MdLine) {
    let mut rest = text.trim();
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let lower = rest.get(..13).map(str::to_lowercase).unwrap_or_default();
        if let Some(r) = rest
            .strip_prefix("[x]")
            .or_else(|| rest.strip_prefix("[X]"))
        {
            line.marks.push(CheckMark {
                before: line.words.len(),
                checked: true,
            });
            rest = r;
            continue;
        }
        if let Some(r) = rest.strip_prefix("[ ]") {
            line.marks.push(CheckMark {
                before: line.words.len(),
                checked: false,
            });
            rest = r;
            continue;
        }
        if lower.starts_with("[handwritten:")
            && let Some(end) = rest.find(']')
        {
            for w in rest[13..end].split_whitespace() {
                line.words.push(w.to_owned());
                line.handwritten.push(true);
            }
            rest = &rest[end + 1..];
            continue;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let mut word = &rest[..end];
        // Emphasis wrappers are not page text.
        for wrap in ["**", "__"] {
            if word.len() > 4 && word.starts_with(wrap) && word.ends_with(wrap) {
                word = &word[2..word.len() - 2];
            }
        }
        if !word.is_empty() {
            line.words.push(word.to_owned());
            line.handwritten.push(false);
        }
        rest = &rest[end..];
    }
}

fn split_cells(row: &str) -> Vec<String> {
    let t = row.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = t.strip_suffix('|').unwrap_or(t);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'|') {
            cur.push('|');
            chars.next();
        } else if c == '|' {
            cells.push(cur.trim().to_owned());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    cells.push(cur.trim().to_owned());
    cells
}

fn is_separator(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|c| {
            let c = c.trim();
            !c.is_empty() && c.trim_matches(':').chars().all(|ch| ch == '-') && c.contains('-')
        })
}

fn mark_block(line: &str) -> Option<(MarkKind, Option<String>)> {
    let t = line.trim();
    if !(t.starts_with('[') && t.ends_with(']')) || t[1..].contains('[') {
        return None;
    }
    let inner = &t[1..t.len() - 1];
    let (name, label) = match inner.split_once(':') {
        Some((n, l)) => (
            n.trim().to_lowercase(),
            Some(l.trim().to_owned()).filter(|l| !l.is_empty()),
        ),
        None => (inner.trim().to_lowercase(), None),
    };
    let kind = match name.as_str() {
        "signature" => MarkKind::Signature,
        "stamp" => MarkKind::Stamp,
        "logo" => MarkKind::Logo,
        "image" => MarkKind::Image,
        _ => return None,
    };
    Some((kind, label))
}

struct Builder {
    out: Normalized,
    zone: Zone,
    current: Option<MdBlock>,
    table_rows: Vec<Vec<String>>,
    table_header: usize,
}

impl Builder {
    fn flush(&mut self) {
        self.flush_table();
        if let Some(b) = self.current.take() {
            self.out.blocks.push(b);
        }
    }

    fn flush_table(&mut self) {
        if self.table_rows.is_empty() {
            return;
        }
        let rows = std::mem::take(&mut self.table_rows);
        let cols = rows[0].len().max(1);
        let mut fixed = Vec::with_capacity(rows.len());
        for mut row in rows {
            if row.len() < cols {
                row.resize(cols, String::new());
                self.out.table_reshaped = true;
            } else if row.len() > cols {
                let overflow: Vec<String> =
                    row.drain(cols - 1..).filter(|c| !c.is_empty()).collect();
                row.push(overflow.join(" "));
                self.out.table_reshaped = true;
            }
            fixed.push(row);
        }
        let lines = fixed
            .iter()
            .map(|row| {
                let mut line = MdLine::default();
                for cell in row {
                    let start = line.words.len();
                    tokenize(cell, &mut line);
                    line.cells.push((start, line.words.len()));
                }
                line
            })
            .collect();
        self.out.blocks.push(MdBlock {
            kind: MdKind::Table,
            zone: self.zone,
            lines,
            label: None,
            box_hint: None,
            table: Some(MdTable {
                header_rows: self.table_header.min(fixed.len()),
                cols,
                rows: fixed,
            }),
        });
        self.table_header = 0;
    }

    fn start(&mut self, kind: MdKind) -> &mut MdBlock {
        let zone = self.zone;
        self.current.get_or_insert(MdBlock {
            kind,
            zone,
            lines: Vec::new(),
            label: None,
            box_hint: None,
            table: None,
        })
    }

    fn apply_comment(&mut self, body: &str) {
        let body = body.trim();
        let lower = body.to_lowercase();
        if let Some(spec) = lower.strip_prefix("box:") {
            let hint = parse_box(spec);
            if let Some(b) = self.current.as_mut() {
                b.box_hint = hint;
            } else if self.table_rows.is_empty()
                && let Some(b) = self.out.blocks.last_mut()
                && b.box_hint.is_none()
            {
                b.box_hint = hint;
            } else if !self.table_rows.is_empty() {
                // A box after a table row: the table's box grows to cover it.
                self.flush_table();
                if let (Some(b), Some(h)) = (self.out.blocks.last_mut(), hint) {
                    b.box_hint = Some(b.box_hint.map_or(h, |o| o.union(&h)));
                }
            }
        } else if lower.starts_with("lang:") {
            self.out.languages = body[5..]
                .split(',')
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect();
        } else if lower == "header" || lower == "footer" {
            self.flush();
            self.zone = if lower == "header" {
                Zone::Header
            } else {
                Zone::Footer
            };
        } else if lower == "/header" || lower == "/footer" {
            self.flush();
            self.zone = Zone::Body;
        }
    }
}

/// Normalizes and parses one region's Page Markdown.
pub fn normalize(markdown: &str) -> Normalized {
    let raw: Vec<String> = markdown
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(clean_line)
        .collect();
    // Step 1: fences, preambles and trailing notes.
    let mut stripped = false;
    let mut lines: Vec<String> = Vec::with_capacity(raw.len());
    for l in raw {
        if is_fence(&l) {
            stripped = true;
            continue;
        }
        lines.push(l);
    }
    if let Some(first) = lines.iter().position(|l| !l.trim().is_empty())
        && is_preamble(&lines[first])
    {
        lines.drain(..=first);
        stripped = true;
    }
    while let Some(last) = lines.iter().rposition(|l| !l.trim().is_empty()) {
        if is_note(&lines[last]) {
            lines.truncate(last);
            stripped = true;
        } else {
            break;
        }
    }
    let mut b = Builder {
        out: Normalized {
            stripped,
            ..Normalized::default()
        },
        zone: Zone::Body,
        current: None,
        table_rows: Vec::new(),
        table_header: 0,
    };
    for line in &lines {
        // Comments may stand alone or trail a line.
        let mut text = line.clone();
        let mut comments = Vec::new();
        while let Some(start) = text.find("<!--") {
            let Some(len) = text[start..].find("-->") else {
                break;
            };
            comments.push(text[start + 4..start + len].to_owned());
            let before = text[..start].trim_end();
            let after = text[start + len + 3..].trim();
            text = if after.is_empty() {
                before.to_owned()
            } else {
                format!("{before} {after}")
            };
        }
        let t = text.trim();
        if t.is_empty() {
            if comments.is_empty() {
                b.flush();
            }
        } else if t.starts_with('|') {
            if let Some(cur) = b.current.take() {
                b.out.blocks.push(cur);
            }
            let cells = split_cells(t);
            if is_separator(&cells) {
                b.table_header = b.table_rows.len();
            } else {
                b.table_rows.push(cells);
            }
        } else {
            b.flush_table();
            let hashes = t.chars().take_while(|&c| c == '#').count();
            if hashes > 0 && t[hashes..].starts_with(' ') {
                b.flush();
                let level = hashes.min(3) as u8;
                let blk = b.start(MdKind::Heading(level));
                let mut ml = MdLine::default();
                tokenize(&t[hashes..], &mut ml);
                blk.lines.push(ml);
                b.flush();
            } else if let Some((kind, label)) = mark_block(t) {
                b.flush();
                let blk = b.start(MdKind::Mark(kind));
                blk.label = label;
                b.flush();
            } else {
                let bullet = ["- ", "* ", "• "].iter().find_map(|p| t.strip_prefix(p));
                let numbered = {
                    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
                    (digits > 0
                        && digits <= 3
                        && (t[digits..].starts_with(". ") || t[digits..].starts_with(") ")))
                    .then_some(t)
                };
                if let Some(item) = bullet.or(numbered) {
                    if b.current.as_ref().is_some_and(|c| c.kind != MdKind::List) {
                        b.flush();
                    }
                    let blk = b.start(MdKind::List);
                    let mut ml = MdLine::default();
                    tokenize(item, &mut ml);
                    blk.lines.push(ml);
                } else {
                    if b.current
                        .as_ref()
                        .is_some_and(|c| !matches!(c.kind, MdKind::Paragraph | MdKind::List))
                    {
                        b.flush();
                    }
                    let blk = b.start(MdKind::Paragraph);
                    let mut ml = MdLine::default();
                    tokenize(t, &mut ml);
                    if !ml.words.is_empty() || !ml.marks.is_empty() {
                        blk.lines.push(ml);
                    }
                }
            }
        }
        for c in comments {
            b.apply_comment(&c);
        }
    }
    b.flush();
    b.out
        .blocks
        .retain(|blk| !blk.lines.is_empty() || matches!(blk.kind, MdKind::Mark(_)));
    // Step 3: hyphenation across line breaks inside a block.
    for blk in &mut b.out.blocks {
        if blk.kind == MdKind::Table {
            continue;
        }
        let n = blk.lines.len();
        for i in 0..n.saturating_sub(1) {
            let ends = blk.lines[i].words.last().is_some_and(|w| {
                let mut cs = w.chars().rev();
                cs.next() == Some('-') && cs.next().is_some_and(char::is_alphabetic)
            });
            let next_lower = blk.lines[i + 1]
                .words
                .first()
                .and_then(|w| w.chars().next())
                .is_some_and(char::is_lowercase);
            blk.lines[i].hyphen_continues = ends && next_lower;
        }
    }
    b.out
}

/// The blocks' text with hyphenated line breaks joined (`inter-` +
/// `national` → `international`), lines by newlines, blocks by blank lines:
/// the form handed to Extract.
pub fn joined_text(blocks: &[MdBlock]) -> String {
    let mut out = String::new();
    for (bi, blk) in blocks.iter().enumerate() {
        if bi > 0 {
            out.push_str("\n\n");
        }
        if let Some(t) = &blk.table {
            for row in &t.rows {
                out.push_str(&format!("| {} |\n", row.join(" | ")));
            }
            continue;
        }
        for (li, line) in blk.lines.iter().enumerate() {
            let mut words = line.words.clone();
            if line.hyphen_continues
                && let Some(last) = words.last_mut()
            {
                last.pop();
                out.push_str(&words.join(" "));
                continue;
            }
            out.push_str(&words.join(" "));
            if li + 1 < blk.lines.len() {
                out.push('\n');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_fences_preambles_and_notes() {
        let n = normalize(
            "Here is the transcription:\n```markdown\n# Title\n\nBody text here.\n```\nNote: the scan was faint.",
        );
        assert!(n.stripped);
        assert_eq!(n.plain_text(), "Title\n\nBody text here.");
        assert_eq!(n.blocks[0].kind, MdKind::Heading(1));
    }

    #[test]
    fn tables_are_reshaped_to_the_header_width() {
        let n = normalize("| A | B | C |\n|---|---|---|\n| 1 | 2 |\n| 3 | 4 | 5 | 6 |");
        assert!(n.table_reshaped);
        let t = n.blocks[0].table.as_ref().unwrap();
        assert_eq!(
            t.rows,
            vec![
                vec!["A", "B", "C"],
                vec!["1", "2", ""],
                vec!["3", "4", "5 6"]
            ]
        );
        assert_eq!(t.header_rows, 1);
        assert_eq!(n.blocks[0].lines[2].cells, vec![(0, 1), (1, 2), (2, 4)]);
        assert!(!normalize("| a | b |\n| c | d |").table_reshaped);
    }

    #[test]
    fn hyphenation_is_marked_not_rewritten_and_joined_for_extract() {
        let n = normalize("an inter-\nnational deal and a well-known\nFirm");
        assert_eq!(n.blocks[0].lines[0].words.last().unwrap(), "inter-");
        assert!(n.blocks[0].lines[0].hyphen_continues);
        assert!(
            !n.blocks[0].lines[1].hyphen_continues,
            "next line starts upper case"
        );
        assert_eq!(
            joined_text(&n.blocks),
            "an international deal and a well-known\nFirm"
        );
    }

    #[test]
    fn whitespace_nfc_boxes_marks_and_zones() {
        let n = normalize(
            "<!-- lang: hi, en -->\n<!-- header -->\nACME\u{00A0}Corp <!-- box:0.05,0.01,0.3,0.04 -->\n<!-- /header -->\nCafe\u{301}  [x] Yes [ ] No\n<!-- box:2,0.5,nan,0.6 -->\n\n[stamp: PAID]\nSigned [handwritten: J. Doe] [illegible]",
        );
        assert_eq!(n.languages, vec!["hi", "en"]);
        assert_eq!(n.blocks[0].zone, Zone::Header);
        assert_eq!(n.blocks[0].lines[0].words, vec!["ACME", "Corp"]);
        assert_eq!(n.blocks[0].box_hint, Some(BoxN::new(0.05, 0.01, 0.3, 0.04)));
        let l = &n.blocks[1].lines[0];
        assert_eq!(l.words, vec!["Café", "Yes", "No"]);
        assert_eq!(
            l.marks,
            vec![
                CheckMark {
                    before: 1,
                    checked: true
                },
                CheckMark {
                    before: 2,
                    checked: false
                }
            ]
        );
        assert_eq!(n.blocks[1].box_hint, None, "malformed box dropped");
        assert_eq!(n.blocks[2].kind, MdKind::Mark(MarkKind::Stamp));
        assert_eq!(n.blocks[2].label.as_deref(), Some("PAID"));
        let s = &n.blocks[3].lines[0];
        assert_eq!(s.words, vec!["Signed", "J.", "Doe", "[illegible]"]);
        assert_eq!(s.handwritten, vec![false, true, true, false]);
        assert!(n.has_illegible());
        assert!(parse_box("0.5,0.5,0.5,0.9").is_none(), "empty box");
        assert_eq!(
            parse_box("-1, 0.2, 0.4, 1.7"),
            Some(BoxN::new(0.0, 0.2, 0.4, 1.0))
        );
    }

    #[test]
    fn lists_and_paragraph_breaks() {
        let n = normalize("Intro line\nsecond line\n\n- first item\n- second item\n1. numbered");
        assert_eq!(n.blocks.len(), 2);
        assert_eq!(n.blocks[0].lines.len(), 2);
        assert_eq!(n.blocks[1].kind, MdKind::List);
        assert_eq!(n.blocks[1].lines[2].words, vec!["1.", "numbered"]);
    }
}
