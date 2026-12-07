//! Writes the Extract golden example `golden-example/inv-0001` (a small
//! synthetic invoice at 100 dpi with Read truth and Extract truth):
//!
//! ```text
//! cargo run -p ocr-eval --example golden_invoice -- crates/ocr-eval/golden-example/inv-0001
//! ```
//!
//! The page is drawn with the repository's Liberation fonts; every word's
//! truth box is its measured ink box. Values are printed as the Extract
//! truth states them, so grounding finds each one on the page.

use ocr_eval::synth::FontLibrary;
use ocr_eval::synth::render::{Canvas, TextPainter};
use serde_json::{Value, json};

const DPI: f64 = 100.0;
const WIDTH: u32 = 827;
const HEIGHT: u32 = 1169;

/// (block kind, font index, size in points, lines)
type Block = (&'static str, usize, f64, Vec<&'static str>);

fn blocks() -> Vec<Block> {
    vec![
        ("title", 2, 20.0, vec!["INVOICE"]),
        (
            "text",
            0,
            11.0,
            vec!["Northwind Supplies Ltd", "12 Harbour Road, Leeds"],
        ),
        (
            "key_value",
            0,
            11.0,
            vec![
                "Invoice Number: INV-2026-0042",
                "Invoice Date: 2026-03-14",
                "Bill To: Contoso Bakery",
            ],
        ),
        (
            "text",
            0,
            11.0,
            vec![
                "Description Qty Rate Amount",
                "Flour sack 4 12.50 50.00",
                "Sugar bag 10 3.20 32.00",
                "Yeast pack 6 1.75 10.50",
            ],
        ),
        (
            "text",
            0,
            11.0,
            vec!["Subtotal: 92.50", "Tax: 18.50", "Total: 111.00"],
        ),
    ]
}

fn r4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn geometry(r: [f64; 4]) -> Value {
    let b = [
        r4(r[0] / WIDTH as f64),
        r4(r[1] / HEIGHT as f64),
        r4(r[2] / WIDTH as f64),
        r4(r[3] / HEIGHT as f64),
    ];
    json!({
        "bbox": b,
        "polygon": [
            {"x": b[0], "y": b[1]}, {"x": b[2], "y": b[1]},
            {"x": b[2], "y": b[3]}, {"x": b[0], "y": b[3]}
        ]
    })
}

fn union(a: Option<[f64; 4]>, r: [f64; 4]) -> [f64; 4] {
    match a {
        None => r,
        Some(a) => [
            a[0].min(r[0]),
            a[1].min(r[1]),
            a[2].max(r[2]),
            a[3].max(r[3]),
        ],
    }
}

fn main() {
    let out = std::path::PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("usage: golden_invoice OUT_DIR"),
    );
    let lib = FontLibrary::load_default();
    let mut painter = TextPainter::new(&lib);
    let mut canvas = Canvas::new(WIDTH, HEIGHT);
    let margin = DPI * 0.9;
    let mut y = DPI * 0.8;
    let mut page_blocks = Vec::new();
    for (bi, (kind, font, pt, lines)) in blocks().into_iter().enumerate() {
        let size = pt * DPI / 72.0;
        let space = painter.shape(font, " ", size).advance.max(size * 0.25);
        let mut line_values = Vec::new();
        let mut block_box: Option<[f64; 4]> = None;
        for text in lines {
            let baseline = y + size * 0.85;
            let mut x = margin;
            let mut words = Vec::new();
            let mut line_box: Option<[f64; 4]> = None;
            for w in text.split_whitespace() {
                let shaped = painter.shape(font, w, size);
                let glyphs = painter.draw(&mut canvas, &shaped, x, baseline);
                let rect = glyphs
                    .iter()
                    .filter_map(|g| g.1)
                    .fold(None, |a: Option<[f64; 4]>, r| Some(union(a, r)))
                    .expect("every word has ink");
                line_box = Some(union(line_box, rect));
                words.push(json!({
                    "text": w, "geometry": geometry(rect), "confidence": 1.0,
                    "text_type": "printed", "symbols": [],
                    "provenance": {"source": "model_read", "reads": 1, "agreement": 1.0}
                }));
                x += shaped.advance + space;
            }
            let lb = line_box.expect("non-empty line");
            block_box = Some(union(block_box, lb));
            line_values.push(json!({"geometry": geometry(lb), "words": words, "direction": "ltr"}));
            y += size * 1.35;
        }
        let bb = block_box.expect("non-empty block");
        page_blocks.push(json!({
            "id": format!("p1-b{bi}"), "kind": kind, "geometry": geometry(bb),
            "paragraphs": [{"geometry": geometry(bb), "lines": line_values}],
            "confidence": 1.0
        }));
        y += 11.0 * DPI / 72.0 * 0.9;
    }
    let page = json!({
        "page_no": 1,
        "source": {"file_name": "source.png", "file_index": 0, "page_in_file": 1},
        "kind": "scanned",
        "size": {"width_px": WIDTH, "height_px": HEIGHT, "dpi": DPI, "rotation": 0, "skew_degrees": 0.0},
        "languages": ["en"], "scripts": ["Latn"], "direction": "ltr",
        "blocks": page_blocks, "tables": [], "key_values": [], "selection_elements": [],
        "alignment": "exact", "confidence": 1.0, "flags": [], "charged": true
    });
    let item = |d: &str, q: &str, r: &str, a: &str| json!({"description": d, "quantity": q, "rate": r, "amount": a});
    let document = json!({
        "type": "invoice", "type_confidence": 1.0, "pages": [1], "document_inconsistent": false,
        "fields": {
            "vendor_name": "Northwind Supplies Ltd",
            "invoice_number": "INV-2026-0042",
            "invoice_date": "2026-03-14",
            "buyer_name": "Contoso Bakery",
            "subtotal": "92.50",
            "tax_total": "18.50",
            "total": "111.00"
        },
        "line_items": [
            item("Flour sack", "4", "12.50", "50.00"),
            item("Sugar bag", "10", "3.20", "32.00"),
            item("Yeast pack", "6", "1.75", "10.50")
        ],
        "checks": [
            {"name": "items_sum_to_subtotal", "passed": true},
            {"name": "totals_add_up", "passed": true},
            {"name": "quantity_times_rate", "passed": true}
        ]
    });
    std::fs::create_dir_all(&out).expect("output directory");
    let img = ocr_raster::GrayImage::from_raw(WIDTH, HEIGHT, canvas.gray()).expect("size");
    std::fs::write(
        out.join("source.png"),
        ocr_raster::encode_png_gray(&img).expect("png"),
    )
    .expect("source.png");
    std::fs::write(
        out.join("expected.json"),
        serde_json::to_vec(&json!({"pages": [page], "documents": [document]})).expect("json"),
    )
    .expect("expected.json");
    let meta = json!({
        "difficulty": "clean",
        "doc_type": "invoice",
        "languages": ["en"],
        "tags": ["synthetic", "extract"],
        "notes": "examples/golden_invoice.rs at 100 dpi: Read truth and Extract truth"
    });
    std::fs::write(
        out.join("meta.json"),
        serde_json::to_vec_pretty(&meta).expect("json"),
    )
    .expect("meta.json");
}
