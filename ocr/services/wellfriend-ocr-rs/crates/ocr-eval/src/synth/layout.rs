//! Page composition: places text, tables, form rows and checkboxes on a
//! clean canvas and records the ground truth in clean-page pixels.

use ocr_core::BlockKind;
use serde::{Deserialize, Serialize};

use super::fonts::{FontLibrary, FontStyle, SynthScript};
use super::render::{Canvas, Layer, Rect, TextPainter, union};
use super::rng::Rng;
use super::text;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    SingleColumn,
    TwoColumns,
    RuledTable,
    BorderlessTable,
    Form,
    /// A title and a note of one to three short sentences (a notice, a
    /// cover slip): few glyphs to judge the page by. Not in the standard
    /// set.
    Short,
    /// A title and a list of lines of one to four words, some led by a
    /// whole number, with no punctuation at all. Not in the standard set.
    WordList,
    /// A title and a ruled table whose headers and cells are words of the
    /// page's script and whole numbers, with no punctuation. Not in the
    /// standard set.
    WordTable,
    /// A title and a form whose labels (no colons), values and options are
    /// words of the page's script, with no punctuation. Not in the
    /// standard set.
    LabelForm,
}

impl Layout {
    pub const ALL: [Layout; 5] = [
        Layout::SingleColumn,
        Layout::TwoColumns,
        Layout::RuledTable,
        Layout::BorderlessTable,
        Layout::Form,
    ];
}

#[derive(Clone, Debug, PartialEq)]
pub struct GtSymbol {
    pub text: String,
    pub rect: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GtWord {
    pub text: String,
    pub rect: Rect,
    pub symbols: Vec<GtSymbol>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct GtLine {
    pub words: Vec<GtWord>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GtBlock {
    pub kind: BlockKind,
    pub paragraphs: Vec<Vec<GtLine>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GtCell {
    pub row: u32,
    pub col: u32,
    pub header: bool,
    pub block: usize,
    pub paragraph: usize,
    pub rect: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GtTable {
    pub rect: Rect,
    pub rows: u32,
    pub cols: u32,
    pub ruled: bool,
    pub cells: Vec<GtCell>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GtCheckbox {
    pub rect: Rect,
    pub selected: bool,
}

/// Ground truth on the clean page, in pixels.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct GtPage {
    pub blocks: Vec<GtBlock>,
    pub tables: Vec<GtTable>,
    pub checkboxes: Vec<GtCheckbox>,
}

impl GtPage {
    /// Every word in reading order.
    pub fn words(&self) -> impl Iterator<Item = &GtWord> {
        self.blocks.iter().flat_map(|b| {
            b.paragraphs
                .iter()
                .flat_map(|p| p.iter().flat_map(|l| l.words.iter()))
        })
    }
}

pub struct Composer<'a> {
    painter: TextPainter<'a>,
    lib: &'a FontLibrary,
    pub canvas: Canvas,
    rng: Rng,
    dpi: f64,
    script: SynthScript,
    pub page: GtPage,
}

fn font_index(lib: &FontLibrary, script: SynthScript, style: FontStyle, rng: &mut Rng) -> usize {
    let c = lib.candidates(script, style);
    let chosen = c[rng.below(c.len())];
    lib.fonts
        .iter()
        .position(|f| std::ptr::eq(f, chosen))
        .unwrap_or(0)
}

impl<'a> Composer<'a> {
    pub fn new(
        lib: &'a FontLibrary,
        width: u32,
        height: u32,
        dpi: f64,
        script: SynthScript,
        rng: Rng,
    ) -> Composer<'a> {
        Composer {
            painter: TextPainter::new(lib),
            lib,
            canvas: Canvas::new(width, height),
            rng,
            dpi,
            script,
            page: GtPage::default(),
        }
    }

    fn pt(&self, points: f64) -> f64 {
        points * self.dpi / 72.0
    }

    fn rtl(&self) -> bool {
        self.script == SynthScript::Arabic
    }

    /// Draws one word with its pen origin at (`x`, `baseline`).
    fn draw_word(
        &mut self,
        font: usize,
        size: f64,
        word: &str,
        x: f64,
        baseline: f64,
    ) -> Option<GtWord> {
        let shaped = self.painter.shape(font, word, size);
        let glyphs = self.painter.draw(&mut self.canvas, &shaped, x, baseline);
        let mut starts: Vec<u32> = glyphs.iter().map(|g| g.0).collect();
        starts.sort_unstable();
        starts.dedup();
        let mut rect: Option<Rect> = None;
        let mut symbols = Vec::new();
        for (i, &start) in starts.iter().enumerate() {
            let end = starts.get(i + 1).map(|&e| e as usize).unwrap_or(word.len());
            let sym_text = word.get(start as usize..end).unwrap_or("").to_string();
            let sym_rect = glyphs
                .iter()
                .filter(|g| g.0 == start)
                .filter_map(|g| g.1)
                .fold(None, |acc: Option<Rect>, r| Some(union(acc, r)));
            if let Some(r) = sym_rect {
                rect = Some(union(rect, r));
                symbols.push(GtSymbol {
                    text: sym_text,
                    rect: r,
                });
            }
        }
        rect.map(|r| GtWord {
            text: word.to_string(),
            rect: r,
            symbols,
        })
    }

    fn width_of(&self, font: usize, size: f64, word: &str) -> f64 {
        self.painter.shape(font, word, size).advance
    }

    /// Draws a line of words starting at `x0` (or ending at `x1` for RTL).
    /// Word spacing: the font's space, at least a quarter em (a third for
    /// non-Latin scripts, whose system fonts often carry narrow spaces).
    fn space(&self, font: usize, size: f64) -> f64 {
        let min = if self.script.is_cased() { 0.25 } else { 0.33 };
        self.width_of(font, size, " ").max(size * min)
    }

    fn draw_line(
        &mut self,
        font: usize,
        size: f64,
        words: &[String],
        x0: f64,
        x1: f64,
        baseline: f64,
    ) -> GtLine {
        let space = self.space(font, size);
        let mut line = GtLine::default();
        let mut pen = if self.rtl() { x1 } else { x0 };
        for w in words {
            let adv = self.width_of(font, size, w);
            let x = if self.rtl() { pen - adv } else { pen };
            if let Some(gw) = self.draw_word(font, size, w, x, baseline) {
                line.words.push(gw);
            }
            pen = if self.rtl() {
                x - space
            } else {
                pen + adv + space
            };
        }
        line
    }

    /// Splits words into lines no wider than `width`.
    fn wrap(&self, font: usize, size: f64, words: &[String], width: f64) -> Vec<Vec<String>> {
        let space = self.space(font, size);
        let mut lines: Vec<Vec<String>> = Vec::new();
        let mut cur: Vec<String> = Vec::new();
        let mut used = 0.0;
        for w in words {
            let adv = self.width_of(font, size, w);
            let need = if cur.is_empty() {
                adv
            } else {
                used + space + adv
            };
            if need > width && !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
                used = adv;
            } else {
                used = need;
            }
            cur.push(w.clone());
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        lines
    }

    fn title(&mut self, x0: f64, x1: f64, y: f64, body: f64) -> f64 {
        let size = body * self.rng.range(1.6, 2.0);
        let font = font_index(self.lib, self.script, FontStyle::Bold, &mut self.rng);
        let words = text::title(&mut self.rng, self.script);
        let baseline = y + size * 0.85;
        let line = self.draw_line(font, size, &words, x0, x1, baseline);
        self.page.blocks.push(GtBlock {
            kind: BlockKind::Title,
            paragraphs: vec![vec![line]],
        });
        y + size * 1.9
    }

    fn page_number(&mut self, x0: f64, x1: f64, bottom: f64, body: f64) {
        if !self.script.is_cased() {
            return;
        }
        let font = font_index(self.lib, self.script, FontStyle::Regular, &mut self.rng);
        let size = body * 0.85;
        let words = vec!["Page".to_string(), format!("{}", 1 + self.rng.below(9))];
        let w = self.width_of(font, size, "Page 9");
        let x = (x0 + x1) / 2.0 - w / 2.0;
        let line = self.draw_line(font, size, &words, x, x + w, bottom - size * 0.3);
        self.page.blocks.push(GtBlock {
            kind: BlockKind::PageNumber,
            paragraphs: vec![vec![line]],
        });
    }

    /// Flows paragraphs through columns; each paragraph piece in a column is a block.
    fn flow_columns(&mut self, columns: &[(f64, f64)], top: f64, bottom: f64, body: f64) {
        let font = font_index(self.lib, self.script, FontStyle::Regular, &mut self.rng);
        let line_h = body * self.rng.range(1.25, 1.45);
        let para_gap = line_h * self.rng.range(0.5, 1.0);
        let (mut col, mut y) = (0usize, top);
        'outer: loop {
            let sentences = 2 + self.rng.below(4);
            let words = text::paragraph(&mut self.rng, self.script, sentences);
            let (x0, x1) = columns[col];
            let lines = self.wrap(font, body, &words, x1 - x0);
            let mut piece: Vec<GtLine> = Vec::new();
            for words in lines {
                if y + line_h > bottom {
                    if !piece.is_empty() {
                        self.page.blocks.push(GtBlock {
                            kind: BlockKind::Text,
                            paragraphs: vec![std::mem::take(&mut piece)],
                        });
                    }
                    col += 1;
                    if col >= columns.len() {
                        break 'outer;
                    }
                    y = top;
                }
                let (x0, x1) = columns[col];
                piece.push(self.draw_line(font, body, &words, x0, x1, y + body * 0.85));
                y += line_h;
            }
            if !piece.is_empty() {
                self.page.blocks.push(GtBlock {
                    kind: BlockKind::Text,
                    paragraphs: vec![piece],
                });
            }
            y += para_gap;
        }
    }

    fn body_size(&mut self) -> f64 {
        let pt = self.rng.range(10.0, 12.5);
        self.pt(pt)
    }

    pub fn compose(&mut self, layout: Layout) {
        let (w, h) = (self.canvas.width as f64, self.canvas.height as f64);
        let margin = self.dpi * self.rng.range(0.85, 1.1);
        let (x0, x1, top, bottom) = (margin, w - margin, margin * 0.8, h - margin * 0.8);
        let body = self.body_size();
        let y = self.title(x0, x1, top, body);
        match layout {
            Layout::SingleColumn => {
                self.flow_columns(&[(x0, x1)], y, bottom - body * 2.5, body);
                self.page_number(x0, x1, bottom, body);
            }
            Layout::TwoColumns => {
                let gutter = self.dpi * self.rng.range(0.3, 0.45);
                let cw = (x1 - x0 - gutter) / 2.0;
                self.flow_columns(
                    &[(x0, x0 + cw), (x1 - cw, x1)],
                    y,
                    bottom - body * 2.5,
                    body,
                );
                self.page_number(x0, x1, bottom, body);
            }
            Layout::WordList => self.word_list(x0, x1, y, bottom, body),
            Layout::WordTable => {
                self.table(x0, x1, y + body, body, true, Some(self.script));
            }
            Layout::LabelForm => self.form(x0, x1, y, bottom, body, Some(self.script)),
            Layout::RuledTable | Layout::BorderlessTable => {
                let y = self.short_paragraph(x0, x1, y, body);
                let y = self.table(x0, x1, y + body, body, layout == Layout::RuledTable, None);
                if y + body * 4.0 < bottom {
                    self.short_paragraph(x0, x1, y + body, body);
                }
            }
            Layout::Form => self.form(x0, x1, y, bottom, body, None),
            Layout::Short => {
                let font = font_index(self.lib, self.script, FontStyle::Regular, &mut self.rng);
                let sentences = 1 + self.rng.below(3);
                let words = text::note(&mut self.rng, self.script, sentences);
                let line_h = body * 1.35;
                let mut lines = Vec::new();
                let mut y = y;
                for l in self.wrap(font, body, &words, x1 - x0) {
                    lines.push(self.draw_line(font, body, &l, x0, x1, y + body * 0.85));
                    y += line_h;
                }
                self.page.blocks.push(GtBlock {
                    kind: BlockKind::Text,
                    paragraphs: vec![lines],
                });
            }
        }
    }

    /// Lines of one to four words with no punctuation, in one or two
    /// columns: on half the pages a third of the lines are led by a whole
    /// number and each line starts with a capital; the other half are plain
    /// lowercase words (an index, a vocabulary column), the page whose
    /// letters alone mislead most when it is turned upside down.
    fn word_list(&mut self, x0: f64, x1: f64, top: f64, bottom: f64, body: f64) {
        let font = font_index(self.lib, self.script, FontStyle::Regular, &mut self.rng);
        let plain = self.rng.chance(0.5);
        let line_h = body * self.rng.range(1.3, 1.6);
        let columns: Vec<(f64, f64)> = if self.rng.chance(0.5) {
            let mid = (x0 + x1) / 2.0;
            vec![(x0, mid - body), (mid + body, x1)]
        } else {
            vec![(x0, x1)]
        };
        for &(cx0, cx1) in &columns {
            let mut lines = Vec::new();
            let mut y = top;
            while y + line_h < bottom {
                let n = 1 + self.rng.below(4);
                let mut words: Vec<String> = Vec::new();
                if !plain && self.rng.chance(0.33) {
                    words.push(format!("{}", 1 + self.rng.below(999)));
                }
                for k in 0..n {
                    words.push(if !plain && k == 0 && words.is_empty() {
                        text::bare_label(&mut self.rng, self.script)
                    } else {
                        text::bare_word(&mut self.rng, self.script)
                    });
                }
                let words = self.wrap(font, body, &words, cx1 - cx0).remove(0);
                lines.push(self.draw_line(font, body, &words, cx0, cx1, y + body * 0.85));
                y += line_h;
            }
            self.page.blocks.push(GtBlock {
                kind: BlockKind::Text,
                paragraphs: vec![lines],
            });
        }
    }

    fn short_paragraph(&mut self, x0: f64, x1: f64, y: f64, body: f64) -> f64 {
        let font = font_index(self.lib, self.script, FontStyle::Regular, &mut self.rng);
        let sentences = 1 + self.rng.below(2);
        let words = text::paragraph(&mut self.rng, self.script, sentences);
        let line_h = body * 1.35;
        let mut lines = Vec::new();
        let mut y = y;
        for l in self.wrap(font, body, &words, x1 - x0) {
            lines.push(self.draw_line(font, body, &l, x0, x1, y + body * 0.85));
            y += line_h;
        }
        self.page.blocks.push(GtBlock {
            kind: BlockKind::Text,
            paragraphs: vec![lines],
        });
        y
    }

    /// A table; `bare` writes headers and cells in that script with no
    /// punctuation (else Latin headers and cells).
    fn table(
        &mut self,
        x0: f64,
        x1: f64,
        top: f64,
        body: f64,
        ruled: bool,
        bare: Option<SynthScript>,
    ) -> f64 {
        let face = bare.unwrap_or(SynthScript::Latin);
        let font = font_index(self.lib, face, FontStyle::Regular, &mut self.rng);
        let bold = font_index(self.lib, face, FontStyle::Bold, &mut self.rng);
        let size = body * 0.95;
        let mut cols = 3 + self.rng.below(3);
        let rows = 8 + self.rng.below(7);
        let mut cells: Vec<Vec<String>> = if let Some(script) = bare {
            let mut headers: Vec<String> = Vec::new();
            while headers.len() < cols {
                let h = text::bare_label(&mut self.rng, script);
                if !headers.contains(&h) {
                    headers.push(h);
                }
            }
            let mut cells = vec![headers];
            for _ in 0..rows {
                cells.push(
                    (0..cols)
                        .map(|_| text::bare_cell(&mut self.rng, script))
                        .collect(),
                );
            }
            cells
        } else {
            let mut headers: Vec<&str> = Vec::new();
            while headers.len() < cols {
                let h = *self.rng.pick(text::TABLE_HEADERS);
                if !headers.contains(&h) {
                    headers.push(h);
                }
            }
            let mut cells: Vec<Vec<String>> = vec![headers.iter().map(|s| s.to_string()).collect()];
            for _ in 0..rows {
                cells.push(
                    headers
                        .iter()
                        .map(|h| text::cell(&mut self.rng, h))
                        .collect(),
                );
            }
            cells
        };
        let pad = size * 0.5;
        let gap = if ruled { 0.0 } else { size * 2.5 };
        let mut widths: Vec<f64>;
        loop {
            widths = (0..cols)
                .map(|c| {
                    cells
                        .iter()
                        .enumerate()
                        .map(|(r, row)| {
                            self.width_of(if r == 0 { bold } else { font }, size, &row[c])
                        })
                        .fold(0.0, f64::max)
                        + 2.0 * pad
                })
                .collect();
            if widths.iter().sum::<f64>() + gap * (cols - 1) as f64 <= x1 - x0 || cols <= 2 {
                break;
            }
            cols -= 1;
            for row in cells.iter_mut() {
                row.truncate(cols);
            }
        }
        // Spread spare width over the columns.
        let spare = ((x1 - x0) - widths.iter().sum::<f64>() - gap * (cols - 1) as f64).max(0.0)
            * self.rng.range(0.2, 0.8);
        for w in widths.iter_mut() {
            *w += spare / cols as f64;
        }
        let row_h = size * self.rng.range(1.8, 2.2);
        let thick = (self.dpi / 100.0).round().max(2.0);
        let mut xs = vec![x0];
        for (c, w) in widths.iter().enumerate() {
            let last = *xs.last().unwrap_or(&x0);
            xs.push(last + w + if c + 1 < cols { gap } else { 0.0 });
        }
        let table_w = xs[cols] - x0;
        let table_h = row_h * (rows + 1) as f64;
        let block = self.page.blocks.len();
        let mut paragraphs = Vec::new();
        let mut gt_cells = Vec::new();
        for (r, row) in cells.iter().enumerate() {
            let ry = top + r as f64 * row_h;
            for c in 0..cols {
                let cx0 = xs[c];
                let cx1 = cx0 + widths[c];
                let baseline = ry + row_h * 0.5 + size * 0.33;
                let words: Vec<String> = row[c].split(' ').map(str::to_string).collect();
                let line = self.draw_line(
                    if r == 0 { bold } else { font },
                    size,
                    &words,
                    cx0 + pad,
                    cx1 - pad,
                    baseline,
                );
                gt_cells.push(GtCell {
                    row: r as u32,
                    col: c as u32,
                    header: r == 0,
                    block,
                    paragraph: paragraphs.len(),
                    rect: [cx0, ry, cx1, ry + row_h],
                });
                paragraphs.push(vec![line]);
            }
        }
        if ruled {
            for r in 0..=rows + 1 {
                let y = top + r as f64 * row_h;
                self.canvas.fill_rect(
                    Layer::Marks,
                    [x0, y - thick / 2.0, x0 + table_w, y + thick / 2.0],
                );
            }
            for &x in &xs {
                self.canvas.fill_rect(
                    Layer::Marks,
                    [
                        x - thick / 2.0,
                        top - thick / 2.0,
                        x + thick / 2.0,
                        top + table_h + thick / 2.0,
                    ],
                );
            }
        }
        self.page.blocks.push(GtBlock {
            kind: BlockKind::Table,
            paragraphs,
        });
        self.page.tables.push(GtTable {
            rect: [x0, top, x0 + table_w, top + table_h],
            rows: (rows + 1) as u32,
            cols: cols as u32,
            ruled,
            cells: gt_cells,
        });
        top + table_h
    }

    fn checkbox(&mut self, x: f64, baseline: f64, size: f64, selected: bool) -> f64 {
        let s = (size * 0.8).round();
        let t = (size / 14.0).round().max(2.0);
        let rect = [
            x.round(),
            (baseline - s).round(),
            x.round() + s,
            baseline.round(),
        ];
        self.canvas
            .fill_rect(Layer::Marks, [rect[0], rect[1], rect[2], rect[1] + t]);
        self.canvas
            .fill_rect(Layer::Marks, [rect[0], rect[3] - t, rect[2], rect[3]]);
        self.canvas
            .fill_rect(Layer::Marks, [rect[0], rect[1], rect[0] + t, rect[3]]);
        self.canvas
            .fill_rect(Layer::Marks, [rect[2] - t, rect[1], rect[2], rect[3]]);
        if selected {
            let i = t * 2.0;
            if self.rng.chance(0.5) {
                self.canvas.stroke(
                    Layer::Marks,
                    (rect[0] + i, rect[1] + i),
                    (rect[2] - i, rect[3] - i),
                    t,
                );
                self.canvas.stroke(
                    Layer::Marks,
                    (rect[2] - i, rect[1] + i),
                    (rect[0] + i, rect[3] - i),
                    t,
                );
            } else {
                let mid = (rect[0] + s * 0.4, rect[3] - i);
                self.canvas
                    .stroke(Layer::Marks, (rect[0] + i, rect[1] + s * 0.5), mid, t * 1.2);
                self.canvas
                    .stroke(Layer::Marks, mid, (rect[2] - i, rect[1] + i), t * 1.2);
            }
        }
        self.page.checkboxes.push(GtCheckbox { rect, selected });
        s
    }

    /// A form; `bare` writes labels (no colons), values and options in that
    /// script with no punctuation.
    fn form(
        &mut self,
        x0: f64,
        x1: f64,
        top: f64,
        bottom: f64,
        body: f64,
        bare: Option<SynthScript>,
    ) {
        let face = bare.unwrap_or(SynthScript::Latin);
        let font = font_index(self.lib, face, FontStyle::Regular, &mut self.rng);
        let bold = font_index(self.lib, face, FontStyle::Bold, &mut self.rng);
        let size = body;
        let value_x = x0 + self.dpi * self.rng.range(1.4, 1.8);
        let row_h = size * self.rng.range(2.2, 2.8);
        let thick = (self.dpi / 100.0).round().max(2.0);
        let mut y = top + size;
        let mut row = 0;
        while y + row_h < bottom {
            let baseline = y + size * 0.85;
            let label = match bare {
                Some(script) => text::bare_label(&mut self.rng, script),
                None => text::FORM_LABELS[row % text::FORM_LABELS.len()].to_string(),
            };
            let mut line = self.draw_line(
                bold,
                size,
                std::slice::from_ref(&label),
                x0,
                value_x,
                baseline,
            );
            if row % 3 == 2 {
                // Checkbox options.
                let mut x = value_x;
                let n = 2 + self.rng.below(3);
                for _ in 0..n {
                    let opt = match bare {
                        Some(script) => text::bare_label(&mut self.rng, script),
                        None => self.rng.pick(text::OPTIONS).to_string(),
                    };
                    let selected = self.rng.chance(0.45);
                    let s = self.checkbox(x, baseline, size, selected);
                    x += s + size * 0.45;
                    let w = self.width_of(font, size, &opt);
                    if x + w > x1 {
                        break;
                    }
                    let l =
                        self.draw_line(font, size, std::slice::from_ref(&opt), x, x + w, baseline);
                    line.words.extend(l.words);
                    x += w + size * 1.6;
                }
                self.page.blocks.push(GtBlock {
                    kind: BlockKind::Text,
                    paragraphs: vec![vec![line]],
                });
            } else {
                let n = 1 + self.rng.below(4);
                let words: Vec<String> = (0..n)
                    .map(|_| match bare {
                        Some(script) => text::bare_word(&mut self.rng, script),
                        None => {
                            let script = if self.script.is_cyrillic() {
                                self.script
                            } else {
                                SynthScript::Latin
                            };
                            text::word(&mut self.rng, script)
                        }
                    })
                    .collect();
                let value = self.draw_line(font, size, &words, value_x + size * 0.3, x1, baseline);
                line.words.extend(value.words);
                let uy = baseline + size * 0.3;
                self.canvas
                    .fill_rect(Layer::Marks, [value_x, uy, x1, uy + thick]);
                self.page.blocks.push(GtBlock {
                    kind: BlockKind::KeyValue,
                    paragraphs: vec![vec![line]],
                });
            }
            y += row_h;
            row += 1;
        }
    }
}
