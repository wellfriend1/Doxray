//! QF-4700 (security assessment 2026-11-10 WF-17, WF-18, WF-19, WF-56,
//! WF-100): the worker's CPU stages run in isolated children of the worker
//! binary. A stage that aborts, overflows its stack, allocates without bound
//! or never ends costs only its own child: this test process (standing in for
//! the worker) survives, gets an error, and runs the next stage normally.

use std::sync::Once;
use std::time::{Duration, Instant};

use ocr_core::OcrErrorCode;
use ocr_intake::IntakeOptions;
use ocr_worker::sandbox::{self, ChildLimits, Isolation, PROBES_ENV};

static SETUP: Once = Once::new();

fn setup() {
    SETUP.call_once(|| {
        let mut limits = ChildLimits::from_lookup(
            env!("CARGO_BIN_EXE_wellfriend-ocr-worker").into(),
            |name| match name {
                "WELLFRIEND_OCR_STAGE_MEMORY_MB" => Some("512".into()),
                "WELLFRIEND_OCR_STAGE_TIMEOUT_SECONDS" => Some("10".into()),
                "WELLFRIEND_OCR_PAGE_TIMEOUT_SECONDS" => Some("10".into()),
                _ => None,
            },
        );
        limits.extra_env.push((PROBES_ENV.into(), "1".into()));
        sandbox::configure(Isolation::Child(limits));
        ocr_worker::cpu::configure(2);
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stage_that_crashes_or_never_ends_fails_alone() {
    setup();
    sandbox::probe("ok").await.expect("a clean stage completes");
    for kind in ["abort", "overflow", "allocate"] {
        let started = Instant::now();
        let error = sandbox::probe(kind).await.expect_err(kind);
        assert_eq!(error.code, OcrErrorCode::FileCorrupt, "{kind}: {error}");
        assert!(started.elapsed() < Duration::from_secs(30), "{kind}");
    }
    let started = Instant::now();
    let error = sandbox::probe("spin").await.expect_err("spin");
    assert_eq!(error.code, OcrErrorCode::EngineTimeout);
    assert!(started.elapsed() < Duration::from_secs(30));
    // The process is intact and the next stage runs.
    sandbox::probe("ok").await.expect("still working");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_stage_kills_its_child() {
    setup();
    let spin = tokio::spawn(sandbox::probe("spin"));
    tokio::time::sleep(Duration::from_millis(500)).await;
    spin.abort();
    let _ = spin.await;
    // Both CPU slots are free again at once: two clean stages run together.
    let started = Instant::now();
    let (a, b) = tokio::join!(sandbox::probe("ok"), sandbox::probe("ok"));
    a.unwrap();
    b.unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
}

fn eml(body: &str) -> Vec<u8> {
    format!("From: a@b.c\r\nTo: d@e.f\r\nSubject: hello\r\nDate: Mon, 1 Jan 2024 00:00:00 +0000\r\nContent-Type: text/plain\r\n\r\n{body}")
        .into_bytes()
}

#[tokio::test(flavor = "multi_thread")]
async fn intake_runs_in_the_child_and_returns_its_units() {
    setup();
    let units = sandbox::intake("note.eml".into(), eml("Dear reader, this is a test."), &IntakeOptions::default())
        .await
        .expect("the stage ran")
        .expect("intake accepted the file");
    assert_eq!(units.len(), 1);
    // Intake's own refusal comes back as such, not as a failed stage.
    let refused = sandbox::intake("x.bin".into(), vec![0u8; 64], &IntakeOptions::default())
        .await
        .expect("the stage ran");
    assert!(refused.is_err());
}

/// A PDF whose page dictionary nests arrays 400,000 deep (WF-19 a), and one
/// whose content fans forms out 10^20 times (WF-17).
fn hostile_pdfs() -> Vec<Vec<u8>> {
    fn build(objects: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend(body);
            out.extend(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for o in offsets {
            out.extend(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
        out
    }
    fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut s = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        s.extend(data);
        s.extend(b"\nendstream");
        s
    }
    let depth = 400_000;
    let nested = build(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /X {}{} >>", "[".repeat(depth), "]".repeat(depth)).into_bytes(),
    ]);
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /XObject << /F 5 0 R >> >> >>".to_vec(),
        stream("", b"/F Do"),
    ];
    for level in 0..20 {
        let last = level == 19;
        let resources = if last { "<< >>".to_string() } else { format!("<< /XObject << /F {} 0 R >> >>", 6 + level) };
        let body = if last { b"0 0 1 1 re f".to_vec() } else { b"/F Do ".repeat(10) };
        objects.push(stream(&format!("/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources {resources}"), &body));
    }
    vec![nested, build(&objects)]
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_pdfs_end_in_bounded_time_and_the_worker_carries_on() {
    setup();
    for pdf in hostile_pdfs() {
        let started = Instant::now();
        let _ = sandbox::intake("hostile.pdf".into(), pdf.clone(), &IntakeOptions { render_pdf_pages: false, ..Default::default() }).await;
        let (mut rx, task) = sandbox::render_pages(pdf, None, vec![1]);
        let mut seen = 0;
        while let Some((page, _image)) = rx.recv().await {
            assert_eq!(page, 1);
            seen += 1;
        }
        let _ = task.await;
        assert_eq!(seen, 1, "the page is reported (rendered or not)");
        assert!(started.elapsed() < Duration::from_secs(60), "{:?}", started.elapsed());
    }
    sandbox::probe("ok").await.expect("still working");
}
