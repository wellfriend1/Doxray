//! Isolated CPU stages (security assessment 2026-11-10 WF-17, WF-18, WF-19,
//! WF-56, WF-100, WF-22).
//!
//! Intake, PDF page rendering and output rendering parse customer files with
//! large decoders (PDF, images, e-mail, office archives). In the service they
//! run in a child process of this binary (`wellfriend-ocr-worker
//! --ocr-cpu-stage`), one per stage, with:
//!
//! - an address-space limit (`RLIMIT_AS`) and a CPU-time limit
//!   (`RLIMIT_CPU`), so a decompression bomb or an endless loop ends the
//!   child, not the worker;
//! - a wall-clock deadline after which the parent kills the child; the child
//!   is also killed when the task's future is dropped (lost lease, cancelled
//!   job) and when the worker itself dies (`PR_SET_PDEATHSIG`);
//! - an empty environment (no database URL, storage or envelope keys), no
//!   core dumps, and stdin/stdout as its only channel.
//!
//! A stack overflow or an allocation abort inside a decoder therefore kills
//! only that child; the worker records the stage as failed and carries on
//! with every other tenant's work. [`Isolation::InProcess`] runs the same
//! stage code on a blocking thread (the local CLI and unit tests).
//!
//! Wire format, both directions: frames of `[u32 header length][JSON
//! header][u32 blob count]([u64 blob length][blob])*`, little endian.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use ocr_core::{OcrDocument, OcrError, OcrErrorCode, OcrResult, PageImage, PageUnit};
use ocr_intake::{IntakeOptions, Limits};
use ocr_render::{OutputFormat, RenderOptions, RenderedArtifact, RtlGlyphOrder, ValueKind};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// The first argument that turns the worker binary into a stage child.
pub const CHILD_FLAG: &str = "--ocr-cpu-stage";
/// Set (to `1`) only by tests: lets the child run the crash probes.
pub const PROBES_ENV: &str = "WELLFRIEND_OCR_STAGE_PROBES";

const MAX_HEADER_BYTES: u32 = 64 << 20;
const MAX_BLOBS: u32 = 200_000;
const MAX_BLOB_BYTES: u64 = 2 << 30;
/// Child crashes tolerated while rendering one job's pages before the rest
/// of its pages are kept as text layer only.
const MAX_RENDER_RESTARTS: usize = 3;

/// How CPU stages run.
#[derive(Clone, Debug)]
pub enum Isolation {
    /// On a blocking thread of this process (CLI, unit tests).
    InProcess,
    /// In a child process with limits (the service).
    Child(ChildLimits),
}

/// The limits of one stage child.
#[derive(Clone, Debug)]
pub struct ChildLimits {
    /// This binary (`std::env::current_exe()` in the service).
    pub executable: PathBuf,
    /// `RLIMIT_AS` of the child.
    pub memory_bytes: u64,
    /// Wall-clock limit of an intake or output stage.
    pub stage_timeout: Duration,
    /// Wall-clock limit of one rendered page.
    pub page_timeout: Duration,
    /// Extra environment for the child (tests only; the service passes none).
    pub extra_env: Vec<(String, String)>,
}

impl ChildLimits {
    /// The service defaults: `WELLFRIEND_OCR_STAGE_MEMORY_MB` (1536),
    /// `WELLFRIEND_OCR_STAGE_TIMEOUT_SECONDS` (300) and
    /// `WELLFRIEND_OCR_PAGE_TIMEOUT_SECONDS` (120).
    pub fn from_lookup(executable: PathBuf, lookup: impl Fn(&str) -> Option<String>) -> Self {
        let number = |name: &str, default: u64, min: u64, max: u64| {
            lookup(name)
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(default)
                .clamp(min, max)
        };
        ChildLimits {
            executable,
            memory_bytes: number("WELLFRIEND_OCR_STAGE_MEMORY_MB", 1536, 256, 16_384) << 20,
            stage_timeout: Duration::from_secs(number(
                "WELLFRIEND_OCR_STAGE_TIMEOUT_SECONDS",
                300,
                10,
                3600,
            )),
            page_timeout: Duration::from_secs(number(
                "WELLFRIEND_OCR_PAGE_TIMEOUT_SECONDS",
                120,
                5,
                1800,
            )),
            extra_env: Vec::new(),
        }
    }
}

static ISOLATION: OnceLock<Isolation> = OnceLock::new();

/// Sets how stages run; the first call wins.
pub fn configure(isolation: Isolation) {
    let _ = ISOLATION.set(isolation);
}

/// How stages run (in process until [`configure`] says otherwise).
pub fn isolation() -> &'static Isolation {
    ISOLATION.get_or_init(|| Isolation::InProcess)
}

// ---------------------------------------------------------------------------
// wire types

#[derive(Serialize, Deserialize)]
struct WireLimits {
    max_file_bytes: u64,
    max_pages: u32,
    max_archive_files: usize,
    max_archive_bytes: u64,
    max_compression_ratio: u64,
    max_depth: u32,
    max_pixels: u64,
}

impl From<&Limits> for WireLimits {
    fn from(l: &Limits) -> Self {
        WireLimits {
            max_file_bytes: l.max_file_bytes,
            max_pages: l.max_pages,
            max_archive_files: l.max_archive_files,
            max_archive_bytes: l.max_archive_bytes,
            max_compression_ratio: l.max_compression_ratio,
            max_depth: l.max_depth,
            max_pixels: l.max_pixels,
        }
    }
}

impl From<WireLimits> for Limits {
    fn from(l: WireLimits) -> Self {
        Limits {
            max_file_bytes: l.max_file_bytes,
            max_pages: l.max_pages,
            max_archive_files: l.max_archive_files,
            max_archive_bytes: l.max_archive_bytes,
            max_compression_ratio: l.max_compression_ratio,
            max_depth: l.max_depth,
            max_pixels: l.max_pixels,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct WireImage {
    media_type: String,
    width: u32,
    height: u32,
    dpi: Option<f32>,
    pdf_points: Option<[f32; 2]>,
}

impl WireImage {
    fn split(image: PageImage) -> (WireImage, Vec<u8>) {
        (
            WireImage {
                media_type: image.media_type,
                width: image.width,
                height: image.height,
                dpi: image.dpi,
                pdf_points: image.pdf_points,
            },
            image.bytes,
        )
    }

    fn join(self, bytes: Vec<u8>) -> PageImage {
        PageImage {
            media_type: self.media_type,
            bytes,
            width: self.width,
            height: self.height,
            dpi: self.dpi,
            pdf_points: self.pdf_points,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct WireRenderOptions {
    include_headers_footers: bool,
    pdfa: bool,
    rtl_glyph_order: RtlGlyphOrder,
    html_overlay: bool,
    missing_page_image: Option<String>,
    default_dpi: f32,
    base_name: String,
    field_kinds: BTreeMap<String, String>,
}

fn kind_name(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Text => "text",
        ValueKind::Number => "number",
        ValueKind::Money => "money",
        ValueKind::Date => "date",
    }
}

fn kind_from(name: &str) -> ValueKind {
    match name {
        "number" => ValueKind::Number,
        "money" => ValueKind::Money,
        "date" => ValueKind::Date,
        _ => ValueKind::Text,
    }
}

impl From<RenderOptions> for WireRenderOptions {
    fn from(o: RenderOptions) -> Self {
        WireRenderOptions {
            include_headers_footers: o.include_headers_footers,
            pdfa: o.pdfa,
            rtl_glyph_order: o.rtl_glyph_order,
            html_overlay: o.html_overlay,
            missing_page_image: o.missing_page_image,
            default_dpi: o.default_dpi,
            base_name: o.base_name,
            field_kinds: o
                .field_kinds
                .into_iter()
                .map(|(k, v)| (k, kind_name(v).to_owned()))
                .collect(),
        }
    }
}

impl From<WireRenderOptions> for RenderOptions {
    fn from(o: WireRenderOptions) -> Self {
        RenderOptions {
            include_headers_footers: o.include_headers_footers,
            pdfa: o.pdfa,
            rtl_glyph_order: o.rtl_glyph_order,
            html_overlay: o.html_overlay,
            missing_page_image: o.missing_page_image,
            default_dpi: o.default_dpi,
            base_name: o.base_name,
            field_kinds: o
                .field_kinds
                .into_iter()
                .map(|(k, v)| (k, kind_from(&v)))
                .collect(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct WireArtifact {
    format: OutputFormat,
    file_name: String,
    media_type: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
enum Request {
    /// Blobs: the file.
    Intake {
        name: String,
        password: Option<String>,
        limits: WireLimits,
        render_pdf_pages: bool,
        reference_dpi: f32,
    },
    /// Blobs: the PDF.
    RenderPages {
        password: Option<String>,
        pages: Vec<u32>,
    },
    /// Blobs: the document JSON, then one per image, then one per PDF.
    RenderOutputs {
        formats: Vec<OutputFormat>,
        options: WireRenderOptions,
        images: Vec<(u32, WireImage)>,
        pdfs: Vec<u32>,
    },
    /// Tests only (and only with [`PROBES_ENV`]): `ok`, `abort`, `overflow`,
    /// `spin`, `allocate`.
    Probe { kind: String },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
enum Frame {
    /// Blobs: each unit as `wf_ocr::store::encode_intake_unit` writes it.
    Units,
    /// Blobs: the PNG when `image` is set.
    Page {
        page_in_file: u32,
        image: Option<WireImage>,
    },
    /// Blobs: each artifact's bytes.
    Artifacts { items: Vec<WireArtifact> },
    /// The stage refused the input (a customer-facing code).
    Refused { code: OcrErrorCode, detail: String },
    Done,
}

// ---------------------------------------------------------------------------
// framing (blocking side: the child)

fn write_frame(w: &mut impl Write, header: &impl Serialize, blobs: &[&[u8]]) -> std::io::Result<()> {
    let head = serde_json::to_vec(header).map_err(std::io::Error::other)?;
    w.write_all(&(head.len() as u32).to_le_bytes())?;
    w.write_all(&head)?;
    w.write_all(&(blobs.len() as u32).to_le_bytes())?;
    for blob in blobs {
        w.write_all(&(blob.len() as u64).to_le_bytes())?;
        w.write_all(blob)?;
    }
    w.flush()
}

fn read_frame_blocking<T: for<'de> Deserialize<'de>>(
    r: &mut impl Read,
) -> std::io::Result<(T, Vec<Vec<u8>>)> {
    let mut four = [0u8; 4];
    r.read_exact(&mut four)?;
    let len = u32::from_le_bytes(four);
    if len > MAX_HEADER_BYTES {
        return Err(std::io::Error::other("frame header too large"));
    }
    let mut head = vec![0u8; len as usize];
    r.read_exact(&mut head)?;
    let header = serde_json::from_slice(&head).map_err(std::io::Error::other)?;
    r.read_exact(&mut four)?;
    let count = u32::from_le_bytes(four);
    if count > MAX_BLOBS {
        return Err(std::io::Error::other("too many blobs"));
    }
    let mut blobs = Vec::with_capacity(count.min(1024) as usize);
    for _ in 0..count {
        let mut eight = [0u8; 8];
        r.read_exact(&mut eight)?;
        let n = u64::from_le_bytes(eight);
        if n > MAX_BLOB_BYTES {
            return Err(std::io::Error::other("blob too large"));
        }
        let mut blob = vec![0u8; n as usize];
        r.read_exact(&mut blob)?;
        blobs.push(blob);
    }
    Ok((header, blobs))
}

async fn read_frame_async<T: for<'de> Deserialize<'de>>(
    r: &mut (impl tokio::io::AsyncRead + Unpin),
) -> std::io::Result<(T, Vec<Vec<u8>>)> {
    let len = r.read_u32_le().await?;
    if len > MAX_HEADER_BYTES {
        return Err(std::io::Error::other("frame header too large"));
    }
    let mut head = vec![0u8; len as usize];
    r.read_exact(&mut head).await?;
    let header = serde_json::from_slice(&head).map_err(std::io::Error::other)?;
    let count = r.read_u32_le().await?;
    if count > MAX_BLOBS {
        return Err(std::io::Error::other("too many blobs"));
    }
    let mut blobs = Vec::with_capacity(count.min(1024) as usize);
    for _ in 0..count {
        let n = r.read_u64_le().await?;
        if n > MAX_BLOB_BYTES {
            return Err(std::io::Error::other("blob too large"));
        }
        let mut blob = vec![0u8; n as usize];
        r.read_exact(&mut blob).await?;
        blobs.push(blob);
    }
    Ok((header, blobs))
}

fn encode_request(request: &Request, blobs: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    write_frame(&mut out, request, blobs).expect("writing to a Vec cannot fail");
    out
}

// ---------------------------------------------------------------------------
// the stage code (child and in-process alike)

fn render_one(doc: &ocr_raster::PdfDocument, page_in_file: u32) -> Option<PageImage> {
    let index = page_in_file.saturating_sub(1) as usize;
    doc.render_dpi(index, ocr_raster::REFERENCE_DPI, ocr_raster::MAX_PIXELS)
        .and_then(|dpi| {
            let img = doc.render(index, dpi)?;
            Ok(PageImage {
                media_type: "image/png".into(),
                bytes: ocr_raster::encode_png(&img)?,
                width: img.width(),
                height: img.height(),
                dpi: Some(dpi),
                pdf_points: doc.page_size_points(index).ok().map(|(w, h)| [w, h]),
            })
        })
        .ok()
}

/// Runs one request, writing its frames to `out`.
fn execute(request: Request, mut blobs: Vec<Vec<u8>>, out: &mut dyn FnMut(Frame, Vec<Vec<u8>>)) {
    match request {
        Request::Intake {
            name,
            password,
            limits,
            render_pdf_pages,
            reference_dpi,
        } => {
            let file = blobs.pop().unwrap_or_default();
            let options = IntakeOptions {
                password,
                limits: limits.into(),
                render_pdf_pages,
                reference_dpi,
            };
            match ocr_intake::intake_file(&name, &file, &options) {
                Ok(result) => {
                    let mut encoded = Vec::with_capacity(result.units.len());
                    for unit in result.units {
                        match wf_ocr::store::encode_intake_unit(unit) {
                            Ok(bytes) => encoded.push(bytes),
                            Err(e) => {
                                out(
                                    Frame::Refused {
                                        code: OcrErrorCode::InternalError,
                                        detail: e.to_string(),
                                    },
                                    Vec::new(),
                                );
                                return;
                            }
                        }
                    }
                    out(Frame::Units, encoded);
                }
                Err(error) => out(
                    Frame::Refused {
                        code: error.code,
                        detail: error.detail,
                    },
                    Vec::new(),
                ),
            }
        }
        Request::RenderPages { password, pages } => {
            let pdf = blobs.pop().unwrap_or_default();
            let Ok(doc) = ocr_raster::PdfDocument::open(&pdf, password.as_deref()) else {
                for page_in_file in pages {
                    out(Frame::Page { page_in_file, image: None }, Vec::new());
                }
                return;
            };
            for page_in_file in pages {
                match render_one(&doc, page_in_file) {
                    Some(image) => {
                        let (meta, bytes) = WireImage::split(image);
                        out(
                            Frame::Page {
                                page_in_file,
                                image: Some(meta),
                            },
                            vec![bytes],
                        );
                    }
                    None => out(Frame::Page { page_in_file, image: None }, Vec::new()),
                }
            }
        }
        Request::RenderOutputs {
            formats,
            options,
            images,
            pdfs,
        } => {
            let mut blobs = blobs.into_iter();
            let document: Option<OcrDocument> = blobs
                .next()
                .and_then(|json| serde_json::from_slice(&json).ok());
            let Some(document) = document else {
                out(
                    Frame::Refused {
                        code: OcrErrorCode::InternalError,
                        detail: "the document did not decode".into(),
                    },
                    Vec::new(),
                );
                return;
            };
            let mut page_images = BTreeMap::new();
            for (page_no, meta) in images {
                page_images.insert(page_no, meta.join(blobs.next().unwrap_or_default()));
            }
            let mut source_pdfs = BTreeMap::new();
            for key in pdfs {
                source_pdfs.insert(key, blobs.next().unwrap_or_default());
            }
            match crate::output::render_with(
                &document,
                &formats,
                &page_images,
                &source_pdfs,
                options.into(),
            ) {
                Ok(artifacts) => {
                    let mut items = Vec::with_capacity(artifacts.len());
                    let mut bytes = Vec::with_capacity(artifacts.len());
                    for a in artifacts {
                        items.push(WireArtifact {
                            format: a.format,
                            file_name: a.file_name,
                            media_type: a.media_type,
                        });
                        bytes.push(a.bytes);
                    }
                    out(Frame::Artifacts { items }, bytes);
                }
                Err(error) => out(
                    Frame::Refused {
                        code: error.code,
                        detail: error.detail,
                    },
                    Vec::new(),
                ),
            }
        }
        Request::Probe { kind } => run_probe(&kind),
    }
}

#[inline(never)]
fn deep(n: u64, pad: &mut [u8; 4096]) -> u64 {
    pad[(n % 4096) as usize] = n as u8;
    if n == 0 {
        return pad[0] as u64;
    }
    let mut next = [0u8; 4096];
    next[0] = pad[1];
    deep(n - 1, &mut next).wrapping_add(next[7] as u64)
}

fn run_probe(kind: &str) {
    if std::env::var(PROBES_ENV).as_deref() != Ok("1") {
        return;
    }
    match kind {
        "abort" => std::process::abort(),
        "overflow" => {
            let mut pad = [0u8; 4096];
            let v = deep(u64::MAX, &mut pad);
            std::hint::black_box(v);
        }
        "spin" => loop {
            std::hint::spin_loop();
        },
        "allocate" => {
            let mut held = Vec::new();
            loop {
                let mut chunk = vec![1u8; 64 << 20];
                chunk[4096] = 2;
                held.push(chunk);
            }
        }
        _ => {}
    }
}

/// The child's entry point (`main` calls it for [`CHILD_FLAG`]): one request
/// on stdin, its frames on stdout, then exit.
pub fn child_main() -> ! {
    let mut stdin = std::io::stdin().lock();
    let request = read_frame_blocking::<Request>(&mut stdin);
    drop(stdin);
    let Ok((request, blobs)) = request else {
        std::process::exit(3);
    };
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    let mut failed = false;
    execute(request, blobs, &mut |frame, blobs| {
        let refs: Vec<&[u8]> = blobs.iter().map(Vec::as_slice).collect();
        if write_frame(&mut out, &frame, &refs).is_err() {
            failed = true;
        }
    });
    if failed || write_frame(&mut out, &Frame::Done, &[]).is_err() {
        std::process::exit(4);
    }
    std::process::exit(0)
}

// ---------------------------------------------------------------------------
// the parent side

fn stage_failed(detail: impl Into<String>) -> OcrError {
    OcrError::new(OcrErrorCode::InternalError, detail)
}

/// Starts a stage child with its limits.
fn spawn_child(limits: &ChildLimits) -> OcrResult<tokio::process::Child> {
    let mut command = tokio::process::Command::new(&limits.executable);
    command
        .arg(CHILD_FLAG)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    for (k, v) in &limits.extra_env {
        command.env(k, v);
    }
    let memory = limits.memory_bytes;
    // CPU seconds: the longest wall limit plus slack (single-threaded stages).
    let cpu = limits.stage_timeout.max(limits.page_timeout).as_secs() * 2 + 30;
    #[cfg(unix)]
    unsafe {
        // SAFETY: only async-signal-safe calls (setrlimit, prctl, getppid)
        // between fork and exec.
        command.pre_exec(move || {
            let set = |resource, value: u64| {
                let limit = libc::rlimit {
                    rlim_cur: value as libc::rlim_t,
                    rlim_max: value as libc::rlim_t,
                };
                if libc::setrlimit(resource, &limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            };
            set(libc::RLIMIT_AS, memory)?;
            set(libc::RLIMIT_CPU, cpu)?;
            set(libc::RLIMIT_CORE, 0)?;
            #[cfg(target_os = "linux")]
            {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0);
                if libc::getppid() == 1 {
                    return Err(std::io::Error::other("parent already gone"));
                }
            }
            Ok(())
        });
    }
    command
        .spawn()
        .map_err(|e| stage_failed(format!("stage child did not start: {e}")))
}

/// Writes the request to the child's stdin in the background.
fn feed(child: &mut tokio::process::Child, request: Vec<u8>) -> tokio::task::JoinHandle<()> {
    let stdin = child.stdin.take();
    tokio::spawn(async move {
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(&request).await;
            let _ = stdin.shutdown().await;
        }
    })
}

/// Runs a single-response stage (intake, outputs) in a child: the frames up
/// to `Done`, or an error when the child dies, overruns or breaks protocol.
async fn run_child_stage(
    limits: &ChildLimits,
    request: Vec<u8>,
) -> OcrResult<Vec<(Frame, Vec<Vec<u8>>)>> {
    let mut child = spawn_child(limits)?;
    let feeder = feed(&mut child, request);
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| stage_failed("stage child has no stdout"))?;
    let read = async {
        let mut frames = Vec::new();
        loop {
            let (frame, blobs): (Frame, _) = read_frame_async(&mut stdout).await?;
            if matches!(frame, Frame::Done) {
                return Ok::<_, std::io::Error>(frames);
            }
            frames.push((frame, blobs));
        }
    };
    let outcome = tokio::time::timeout(limits.stage_timeout, read).await;
    feeder.abort();
    match outcome {
        Ok(Ok(frames)) => {
            let _ = child.wait().await;
            Ok(frames)
        }
        Ok(Err(e)) => {
            let _ = child.start_kill();
            let status = child.wait().await.ok();
            // The child died (stack overflow, abort, a memory or CPU limit)
            // or broke protocol: the input does this on every attempt.
            Err(OcrError::new(
                OcrErrorCode::FileCorrupt,
                format!("stage child failed ({e}; {status:?})"),
            ))
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            Err(OcrError::new(
                OcrErrorCode::EngineTimeout,
                "stage child overran its deadline",
            ))
        }
    }
}

/// Runs `request` in process on a CPU slot, collecting its frames.
async fn run_in_process(request: Request, blobs: Vec<Vec<u8>>) -> OcrResult<Vec<(Frame, Vec<Vec<u8>>)>> {
    crate::cpu::run(move || {
        let mut frames = Vec::new();
        execute(request, blobs, &mut |frame, blobs| frames.push((frame, blobs)));
        frames
    })
    .await
}

async fn run_stage(request: Request, blobs: Vec<Vec<u8>>) -> OcrResult<Vec<(Frame, Vec<Vec<u8>>)>> {
    match isolation() {
        Isolation::InProcess => run_in_process(request, blobs).await,
        Isolation::Child(limits) => {
            let _permit = crate::cpu::permit().await?;
            let refs: Vec<&[u8]> = blobs.iter().map(Vec::as_slice).collect();
            let encoded = encode_request(&request, &refs);
            drop(blobs);
            run_child_stage(limits, encoded).await
        }
    }
}

/// Intake of one file. The outer error is a failed stage (the child crashed,
/// ran out of memory or overran its deadline); the inner one is intake's own
/// refusal. A failed stage is reported as `file_corrupt` by the caller: the
/// same file fails the same way on every attempt.
pub async fn intake(
    name: String,
    bytes: Vec<u8>,
    options: &IntakeOptions,
) -> OcrResult<OcrResult<Vec<PageUnit>>> {
    let request = Request::Intake {
        name,
        password: options.password.clone(),
        limits: (&options.limits).into(),
        render_pdf_pages: options.render_pdf_pages,
        reference_dpi: options.reference_dpi,
    };
    let frames = run_stage(request, vec![bytes]).await?;
    for (frame, blobs) in frames {
        match frame {
            Frame::Units => {
                let mut units = Vec::with_capacity(blobs.len());
                for blob in blobs {
                    units.push(
                        wf_ocr::store::decode_intake_unit(&blob)
                            .ok_or_else(|| stage_failed("an intake unit did not decode"))?,
                    );
                }
                return Ok(Ok(units));
            }
            Frame::Refused { code, detail } => return Ok(Err(OcrError::new(code, detail))),
            _ => {}
        }
    }
    Err(stage_failed("intake returned no result"))
}

/// Renders the output formats of a document.
pub async fn render_outputs(
    document: OcrDocument,
    formats: Vec<OutputFormat>,
    images: BTreeMap<u32, PageImage>,
    pdfs: BTreeMap<u32, Vec<u8>>,
    options: RenderOptions,
) -> OcrResult<Vec<RenderedArtifact>> {
    let json = serde_json::to_vec(&document).map_err(|e| stage_failed(e.to_string()))?;
    drop(document);
    let mut blobs = vec![json];
    let mut metas = Vec::with_capacity(images.len());
    for (page_no, image) in images {
        let (meta, bytes) = WireImage::split(image);
        metas.push((page_no, meta));
        blobs.push(bytes);
    }
    let keys: Vec<u32> = pdfs.keys().copied().collect();
    blobs.extend(pdfs.into_values());
    let request = Request::RenderOutputs {
        formats,
        options: options.into(),
        images: metas,
        pdfs: keys,
    };
    let frames = run_stage(request, blobs).await?;
    for (frame, blobs) in frames {
        match frame {
            Frame::Artifacts { items } => {
                if items.len() != blobs.len() {
                    return Err(stage_failed("artifact count mismatch"));
                }
                return Ok(items
                    .into_iter()
                    .zip(blobs)
                    .map(|(item, bytes)| RenderedArtifact {
                        format: item.format,
                        file_name: item.file_name,
                        media_type: item.media_type,
                        bytes,
                    })
                    .collect());
            }
            Frame::Refused { code, detail } => return Err(OcrError::new(code, detail)),
            _ => {}
        }
    }
    Err(stage_failed("output rendering returned no result"))
}

/// Renders PDF pages (1-based numbers in the file) to reference images,
/// sending each as it is ready; `None` is a page that did not render. In a
/// child, a page that crashes the child or overruns `page_timeout` is sent as
/// `None` and the rest continue in a new child (at most
/// [`MAX_RENDER_RESTARTS`] times, then the rest are `None`). Dropping the
/// receiver stops the render and kills its child.
pub fn render_pages(
    pdf: Vec<u8>,
    password: Option<String>,
    pages: Vec<u32>,
) -> (
    mpsc::Receiver<(u32, Option<PageImage>)>,
    tokio::task::JoinHandle<()>,
) {
    let (tx, rx) = mpsc::channel::<(u32, Option<PageImage>)>(2);
    let task = match isolation() {
        Isolation::InProcess => tokio::spawn(async move {
            let _ = crate::cpu::run(move || {
                let request = Request::RenderPages { password, pages };
                execute(request, vec![pdf], &mut |frame, mut blobs| {
                    if let Frame::Page { page_in_file, image } = frame {
                        let image = image.map(|m| m.join(blobs.pop().unwrap_or_default()));
                        let _ = tx.blocking_send((page_in_file, image));
                    }
                });
            })
            .await;
        }),
        Isolation::Child(limits) => {
            let limits = limits.clone();
            tokio::spawn(async move {
                let Ok(_permit) = crate::cpu::permit().await else {
                    return;
                };
                render_pages_in_children(&limits, &pdf, password, pages, &tx).await;
            })
        }
    };
    (rx, task)
}

async fn render_pages_in_children(
    limits: &ChildLimits,
    pdf: &[u8],
    password: Option<String>,
    mut pending: Vec<u32>,
    tx: &mpsc::Sender<(u32, Option<PageImage>)>,
) {
    let mut restarts = 0usize;
    while !pending.is_empty() {
        if restarts > MAX_RENDER_RESTARTS {
            for page_in_file in pending.drain(..) {
                if tx.send((page_in_file, None)).await.is_err() {
                    return;
                }
            }
            return;
        }
        let request = encode_request(
            &Request::RenderPages {
                password: password.clone(),
                pages: pending.clone(),
            },
            &[pdf],
        );
        let Ok(mut child) = spawn_child(limits) else {
            restarts = MAX_RENDER_RESTARTS + 1;
            continue;
        };
        let feeder = feed(&mut child, request);
        let Some(mut stdout) = child.stdout.take() else {
            restarts = MAX_RENDER_RESTARTS + 1;
            continue;
        };
        loop {
            let next = tokio::select! {
                frame = tokio::time::timeout(limits.page_timeout, read_frame_async::<Frame>(&mut stdout)) => frame,
                _ = tx.closed() => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    feeder.abort();
                    return;
                }
            };
            match next {
                Ok(Ok((Frame::Page { page_in_file, image }, mut blobs))) => {
                    pending.retain(|p| *p != page_in_file);
                    let image = image.map(|m| m.join(blobs.pop().unwrap_or_default()));
                    if tx.send((page_in_file, image)).await.is_err() {
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        feeder.abort();
                        return;
                    }
                }
                Ok(Ok((Frame::Done, _))) => {
                    let _ = child.wait().await;
                    feeder.abort();
                    // Pages the child never mentioned did not render.
                    for page_in_file in pending.drain(..) {
                        if tx.send((page_in_file, None)).await.is_err() {
                            return;
                        }
                    }
                    return;
                }
                Ok(Ok(_)) => {}
                // Crashed, killed by a limit, or overran the page deadline:
                // the page it was on did not render; go on in a new child.
                _ => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    feeder.abort();
                    if let Some(culprit) = pending.first().copied() {
                        pending.remove(0);
                        if tx.send((culprit, None)).await.is_err() {
                            return;
                        }
                    }
                    restarts += 1;
                    break;
                }
            }
        }
    }
}

/// Tests only: runs a crash probe through the configured isolation and
/// reports whether the stage completed.
#[doc(hidden)]
pub async fn probe(kind: &str) -> OcrResult<()> {
    run_stage(
        Request::Probe {
            kind: kind.to_owned(),
        },
        Vec::new(),
    )
    .await
    .map(|_| ())
}

/// Parses one request frame from bytes (fuzz/regression helper).
#[doc(hidden)]
pub fn decode_request_for_tests(bytes: &[u8]) -> bool {
    read_frame_blocking::<Request>(&mut &bytes[..]).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_refuse_oversized_headers() {
        let request = Request::RenderPages {
            password: None,
            pages: vec![1, 2],
        };
        let bytes = encode_request(&request, &[b"%PDF"]);
        assert!(decode_request_for_tests(&bytes));
        let mut bad = (MAX_HEADER_BYTES + 1).to_le_bytes().to_vec();
        bad.extend([0u8; 16]);
        assert!(!decode_request_for_tests(&bad));
    }

    #[test]
    fn limits_come_from_the_environment_within_bounds() {
        let limits = ChildLimits::from_lookup("/bin/true".into(), |name| match name {
            "WELLFRIEND_OCR_STAGE_MEMORY_MB" => Some("1".into()),
            "WELLFRIEND_OCR_STAGE_TIMEOUT_SECONDS" => Some("99999".into()),
            _ => None,
        });
        assert_eq!(limits.memory_bytes, 256 << 20);
        assert_eq!(limits.stage_timeout, Duration::from_secs(3600));
        assert_eq!(limits.page_timeout, Duration::from_secs(120));
    }
}
