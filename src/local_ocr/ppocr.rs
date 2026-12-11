//! Optional, operator-installed PP-OCR runner. Only positioned observations leave the worker.

use std::io::{Read, Seek, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use wellfriendpdf_engine::{OcrPage, OcrWord};

use crate::RunError;
use crate::contracts::digest;
use crate::store::Result;

use super::file_hash;

const MAX_REPLY_BYTES: u64 = 2 * 1024 * 1024;
#[cfg(unix)]
const MAX_WARM_INPUT_BYTES: usize = 40 * 1024 * 1024;
const LAYOUT_SHA256: &str = "45bf71750b00739a41fc209f132eb104a4d6b5bb29483c9078164d8b87cf28ba";
const REGION_GEOMETRY: &str = "ppocr-text-region-visual-rows-v1";
const HYBRID_PROFILE: &str = "ppocr-hybrid-precondition-and-xycut-v1";
const MODELS: [&str; 3] = [
    "ch_PP-OCRv5_det_mobile.onnx",
    "ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx",
    "latin_PP-OCRv5_rec_mobile.onnx",
];
const TINY_MODELS: [&str; 3] = [
    "PP-OCRv6_det_tiny.onnx",
    "ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx",
    "PP-OCRv6_rec_tiny.onnx",
];

#[derive(Clone, Copy)]
enum HybridMode {
    Off,
    Combined,
    Image,
    Layout,
    Receipt,
    Residual,
    Issuer,
    LineContrast,
    CtcBeam,
    ParallelLayout,
}

impl HybridMode {
    fn setting(self) -> &'static str {
        match self {
            Self::Off => "0",
            Self::Combined => "1",
            Self::Image => "image",
            Self::Layout => "layout",
            Self::Receipt => "receipt",
            Self::Residual => "residual",
            Self::Issuer => "issuer",
            Self::LineContrast => "line-contrast",
            Self::CtcBeam => "ctc-beam",
            Self::ParallelLayout => "parallel-layout",
        }
    }

    fn fingerprint_marker(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Combined => Some(HYBRID_PROFILE),
            Self::Image => Some("ppocr-hybrid-image-v1"),
            Self::Layout => Some("ppocr-hybrid-layout-v1"),
            Self::Receipt => Some("ppocr-hybrid-receipt-v1"),
            Self::Residual => Some("ppocr-residual-ink-lines-v1"),
            Self::Issuer => Some("ppocr-issuer-header-graph-v1"),
            Self::LineContrast => Some("ppocr-recognition-crop-contrast-v1"),
            Self::CtcBeam => Some("ppocr-bounded-ctc-prefix-beam-v1"),
            Self::ParallelLayout => Some("ppocr-tiny-shared-cpu-layout-v1"),
        }
    }
}

pub(super) struct Engine {
    python: PathBuf,
    script: PathBuf,
    layout: Option<PathBuf>,
    threads: &'static str,
    pub(super) region_geometry: bool,
    pub(super) tiny: bool,
    hybrid: HybridMode,
    #[cfg(unix)]
    socket: Option<PathBuf>,
    pub(super) fingerprint: String,
}

impl Engine {
    pub(super) fn open(languages: &[String], with_layout: bool) -> Result<Option<Self>> {
        let Some(home) = std::env::var_os("DOXRAY_PPOCR_HOME") else {
            return Ok(None);
        };
        // This installation has a Latin recognizer. Other selections continue
        // to use exactly the requested Tesseract packs.
        if !languages.iter().all(|code| matches!(
            code.as_str(), "eng" | "deu" | "fra" | "ita" | "spa" | "por" | "nld" | "pol" | "ind" | "msa"
        )) {
            return Ok(None);
        }
        let home = PathBuf::from(home);
        if !home.is_absolute() {
            return Err(RunError::Invalid("DOXRAY_PPOCR_HOME must be an absolute directory".into()));
        }
        let python = home.join("venv/bin/python");
        let script = home.join("ppocr_worker.py");
        let layout_file = home.join("models/PP-DocLayoutV3.onnx");
        let layout = (with_layout && layout_file.try_exists()?).then_some(layout_file);
        let fast_tiny = match std::env::var("DOXRAY_PPOCR_FAST_TINY").as_deref() {
            Ok("1") => layout.is_none(),
            Ok("0") | Err(std::env::VarError::NotPresent) => false,
            _ => return Err(RunError::Invalid("DOXRAY_PPOCR_FAST_TINY must be 0 or 1".into())),
        };
        let tiny = fast_tiny || match std::env::var("DOXRAY_PPOCR_TINY_LAYOUT").as_deref() {
            Ok("1") => layout.is_some() && matches!(languages, [language] if language == "eng"),
            Ok("0") | Err(std::env::VarError::NotPresent) => false,
            _ => return Err(RunError::Invalid("DOXRAY_PPOCR_TINY_LAYOUT must be 0 or 1".into())),
        };
        let mut files = vec![file_hash(&python, 32 * 1024 * 1024)?, file_hash(&script, 64 * 1024)?];
        for model in if tiny { TINY_MODELS } else { MODELS } {
            files.push(file_hash(&home.join("models").join(model), 64 * 1024 * 1024)?);
        }
        if let Some(layout_file) = &layout {
            let hash = file_hash(layout_file, 160 * 1024 * 1024)?;
            if hash != LAYOUT_SHA256 {
                return Err(RunError::Invalid("configured PP-DocLayoutV3 model does not match its pinned hash".into()));
            }
            files.push(hash);
        }
        let region_geometry = match std::env::var("DOXRAY_PPOCR_REGION_GEOMETRY").as_deref() {
            Ok("1") => layout.is_some(),
            Ok("0") | Err(std::env::VarError::NotPresent) => false,
            _ => return Err(RunError::Invalid("DOXRAY_PPOCR_REGION_GEOMETRY must be 0 or 1".into())),
        };
        if region_geometry {
            files.push(REGION_GEOMETRY.into());
        }
        let hybrid = match std::env::var("DOXRAY_PPOCR_HYBRID").as_deref() {
            Ok("0") | Err(std::env::VarError::NotPresent) => HybridMode::Off,
            Ok("1") => HybridMode::Combined,
            Ok("image") => HybridMode::Image,
            Ok("layout") => HybridMode::Layout,
            Ok("receipt") => HybridMode::Receipt,
            Ok("residual") => HybridMode::Residual,
            Ok("issuer") => HybridMode::Issuer,
            Ok("line-contrast") => HybridMode::LineContrast,
            Ok("ctc-beam") => HybridMode::CtcBeam,
            Ok("parallel-layout") => HybridMode::ParallelLayout,
            _ => return Err(RunError::Invalid(
                "invalid DOXRAY_PPOCR_HYBRID profile".into(),
            )),
        };
        if let Some(marker) = hybrid.fingerprint_marker() {
            files.push(marker.into());
        }
        let threads = match std::env::var("DOXRAY_PPOCR_THREADS").as_deref() {
            Ok("2") => "2",
            Ok("4") => "4",
            Ok("6") => "6",
            Ok("8") => "8",
            Ok("1") | Err(std::env::VarError::NotPresent) => "1",
            _ => return Err(RunError::Invalid("DOXRAY_PPOCR_THREADS must be 1, 2, 4, 6 or 8".into())),
        };
        match threads {
            "2" => files.push("ppocr-two-inference-threads".into()),
            "4" => files.push("ppocr-four-inference-threads".into()),
            "6" => files.push("ppocr-six-inference-threads".into()),
            "8" => files.push("ppocr-eight-inference-threads".into()),
            _ => {}
        }
        #[cfg(unix)]
        let socket = std::env::var_os("DOXRAY_PPOCR_SOCKET").map(PathBuf::from);
        #[cfg(unix)]
        if let Some(path) = &socket {
            use std::os::unix::fs::{FileTypeExt, PermissionsExt};
            let metadata = std::fs::symlink_metadata(path)?;
            if !path.is_absolute() || !metadata.file_type().is_socket() || metadata.permissions().mode() & 0o077 != 0 {
                return Err(RunError::Invalid("DOXRAY_PPOCR_SOCKET must identify a private absolute Unix socket".into()));
            }
            files.push("ppocr-unix-v2-openvino-rec-2026.5.1".into());
        }
        #[cfg(not(unix))]
        if std::env::var_os("DOXRAY_PPOCR_SOCKET").is_some() {
            return Err(RunError::Invalid("DOXRAY_PPOCR_SOCKET is only supported on Unix".into()));
        }
        let fingerprint = digest(serde_json::to_vec(&files)?);
        Ok(Some(Self {
            python, script, layout, threads, region_geometry, tiny, hybrid, fingerprint,
            #[cfg(unix)]
            socket,
        }))
    }

    pub(super) fn uses_xycut(&self) -> bool {
        matches!(self.hybrid, HybridMode::Combined | HybridMode::Layout)
    }

    pub(super) fn uses_receipt_arithmetic(&self) -> bool {
        matches!(self.hybrid, HybridMode::Combined | HybridMode::Receipt)
    }

    pub(super) fn uses_issuer_graph(&self) -> bool {
        matches!(self.hybrid, HybridMode::Issuer)
    }

    pub(super) fn recognize(&self, width: u32, height: u32, rgb: &[u8]) -> Result<PageRead> {
        let output = self.read_worker(width, height, rgb)?;
        let invalid = |_| RunError::Conflict("local_ppocr_invalid_reply".into());
        let (words, regions) = if self.layout.is_some() {
            let reply: LayoutReply = serde_json::from_slice(&output).map_err(invalid)?;
            if reply.regions.len() > 300 {
                return Err(RunError::Conflict("local_ppocr_output_limit".into()));
            }
            if self.region_geometry && reply.regions.iter().any(|region| region.category.is_none()) {
                return Err(RunError::Conflict("local_ppocr_missing_region_category".into()));
            }
            (reply.words, Some(reply.regions))
        } else {
            (serde_json::from_slice(&output).map_err(invalid)?, None)
        };
        Ok(PageRead { page: OcrPage::new(words.into_iter().map(Into::into).collect()), regions })
    }

    fn read_worker(&self, width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>> {
        let header = format!("P6\n{width} {height}\n255\n");
        #[cfg(unix)]
        if let Some(socket) = &self.socket {
            return self.read_warm(socket, &header, rgb);
        }
        let mut input = tempfile::tempfile()?;
        input.write_all(header.as_bytes())?;
        input.write_all(rgb)?;
        input.rewind()?;
        let mut command = Command::new(&self.python);
        command.arg("-I").arg(&self.script).args(&self.layout);
        if self.threads != "1" {
            command.args(["--threads", self.threads]);
        }
        if self.tiny {
            command.arg("--tiny");
        }
        let mut child = command
            .env("DOXRAY_PPOCR_HYBRID", self.hybrid.setting())
            .env("OPENBLAS_NUM_THREADS", "1")
            .env("OMP_NUM_THREADS", "1")
            .stdin(input)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().expect("PP-OCR stdout is piped");
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout.take(MAX_REPLY_BYTES + 1).read_to_end(&mut bytes)?;
            Ok::<_, std::io::Error>(bytes)
        });
        let deadline = Instant::now() + Duration::from_secs(45);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(15)),
                state => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(match state {
                        Err(error) => error.into(),
                        _ => RunError::Conflict("local_ppocr_timeout".into()),
                    });
                }
            }
        };
        let output = reader.join().map_err(|_| RunError::Conflict("local_ppocr_reader_failed".into()))??;
        if output.len() as u64 > MAX_REPLY_BYTES {
            return Err(RunError::Conflict("local_ppocr_output_limit".into()));
        }
        if !status?.success() {
            return Err(RunError::Conflict("local_ppocr_worker_failed".into()));
        }
        Ok(output)
    }

    #[cfg(unix)]
    fn read_warm(&self, path: &std::path::Path, header: &str, rgb: &[u8]) -> Result<Vec<u8>> {
        use std::os::unix::net::UnixStream;

        let len = header.len().saturating_add(rgb.len());
        if len > MAX_WARM_INPUT_BYTES {
            return Err(RunError::Conflict("local_ppocr_input_limit".into()));
        }
        let connection = UnixStream::connect(path)
            .map_err(|error| RunError::Conflict(format!("local_ppocr_socket_unavailable: {}", error.kind())))?;
        connection.set_read_timeout(Some(Duration::from_secs(45)))?;
        connection.set_write_timeout(Some(Duration::from_secs(10)))?;
        let exchange = || -> std::io::Result<Vec<u8>> {
            let mut connection = connection;
            connection.write_all(&(len as u32).to_be_bytes())?;
            let mode = if self.tiny && self.layout.is_none() {
                b'F'
            } else if self.tiny {
                b'T'
            } else if self.layout.is_some() {
                b'L'
            } else {
                b'R'
            };
            connection.write_all(&[mode])?;
            connection.write_all(self.fingerprint.as_bytes())?;
            let mut accepted = [0];
            connection.read_exact(&mut accepted)?;
            if accepted != [1] {
                return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
            }
            connection.write_all(header.as_bytes())?;
            connection.write_all(rgb)?;
            let mut response_length = [0; 4];
            connection.read_exact(&mut response_length)?;
            let len = u32::from_be_bytes(response_length);
            if len == 0 || u64::from(len) > MAX_REPLY_BYTES {
                return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
            }
            let mut response = vec![0; len as usize];
            connection.read_exact(&mut response)?;
            Ok(response)
        };
        exchange().map_err(|error| RunError::Conflict(format!("local_ppocr_socket_reply: {}", error.kind())))
    }
}

pub(super) struct PageRead {
    pub(super) page: OcrPage,
    pub(super) regions: Option<Vec<Region>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LayoutReply {
    words: Vec<ObservedWord>,
    regions: Vec<Region>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Region {
    pub(super) bbox: [f64; 4],
    pub(super) score: f64,
    #[serde(default)]
    pub(super) category: Option<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObservedWord {
    text: String,
    bbox: [f64; 4],
    confidence: f32,
    line_id: u32,
}

impl From<ObservedWord> for OcrWord {
    fn from(word: ObservedWord) -> Self {
        Self { text: word.text, bbox: word.bbox, confidence: word.confidence, line_id: Some(word.line_id) }
    }
}
