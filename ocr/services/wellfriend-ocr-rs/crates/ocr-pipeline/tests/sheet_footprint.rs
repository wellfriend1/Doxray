//! What a dense sheet costs once it is a page: allocations per value in
//! the page, and memory while it is rendered. Measured with a counting
//! allocator (one test per file: the allocator sees every thread).
//!
//! Before: 6 allocations per value (two of them the geometries' polygon
//! vectors); Textract JSON peaked at 18x and Vision JSON at 33x the bytes
//! they write (each response was built as a JSON tree first); canonical
//! JSON was always one buffer of its whole size.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use ocr_core::{EngineVersion, OcrDocument, PageUnit, SourceRef};

struct Counting;

static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let now = NOW.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
            COUNT.fetch_add(1, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        NOW.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// `f`'s result, the bytes allocated at its peak above what was live
/// before it, and its number of allocations.
fn measure<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
    let before = NOW.load(Ordering::Relaxed);
    let count = COUNT.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let out = f();
    (
        out,
        PEAK.load(Ordering::Relaxed) - before,
        COUNT.load(Ordering::Relaxed) - count,
    )
}

#[test]
fn a_dense_sheet_page_and_its_json_renderings_stay_close_to_what_they_hold() {
    let (rows, cols) = (300, 300);
    let cells: Vec<Vec<String>> = (0..rows)
        .map(|r| {
            (0..cols)
                .map(|c| {
                    if c % 2 == 0 {
                        format!("r{r}c{c}")
                    } else {
                        (r * 1000 + c).to_string()
                    }
                })
                .collect()
        })
        .collect();
    let values = rows * cols;
    let unit = PageUnit {
        page_no: 1,
        source: SourceRef {
            file_name: "dense.csv".into(),
            path_in_archive: None,
            file_index: 0,
            page_in_file: 1,
        },
        image: None,
        native_words: None,
        cells: Some(cells.clone()),
        image_sha256: None,
        text_sha256: None,
    };
    let (page, held, allocs) = measure(|| ocr_pipeline::assemble::cells_page(1, &unit, &cells));
    let per_value = allocs as f64 / values as f64;
    eprintln!("page: {held} bytes, {per_value:.2} allocations per value");
    // A word (its text), a cell (its text and word reference) and the
    // vectors' growth: no geometry allocates.
    assert!(per_value < 4.2, "{per_value} allocations per value");
    let doc = OcrDocument {
        job_id: "j".into(),
        engine: EngineVersion::ReadV1,
        pages: vec![page],
        documents: vec![],
        failed_pages: vec![],
        usage: Default::default(),
        shaping: None,
    };
    // Canonical JSON written to a sink holds no copy of itself.
    let mut written = 0usize;
    struct Count<'a>(&'a mut usize);
    impl std::io::Write for Count<'_> {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            *self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (r, peak, _) = measure(|| {
        ocr_render::canonical::write(&doc, std::io::BufWriter::new(Count(&mut written)))
    });
    r.unwrap();
    eprintln!("canonical: {written} bytes written, {peak} bytes peak");
    assert!(peak < 1 << 20, "{peak}");
    // Textract and Vision: the output buffer (grown by doubling) and the
    // page being walked, no JSON tree.
    // (Textract also holds the page's blocks while it writes them.)
    for (name, render, bound) in [
        (
            "textract",
            ocr_render::textract::render as fn(&OcrDocument) -> Vec<u8>,
            4.0,
        ),
        ("vision", ocr_render::vision::render, 3.0),
    ] {
        let (bytes, peak, _) = measure(|| render(&doc));
        let ratio = peak as f64 / bytes.len() as f64;
        eprintln!("{name}: {} bytes, peak {peak} ({ratio:.1}x)", bytes.len());
        assert!(ratio < bound, "{name}: peak {ratio:.1}x its output");
    }
}
