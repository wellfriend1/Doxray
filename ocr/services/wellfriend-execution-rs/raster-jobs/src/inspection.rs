//! Read-only structural inspection; never malware, job or READY authority.
use crate::{Failure, Result, codec, digest, managed, mime, snapshot};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs, path::PathBuf};

pub const PROFILE: &str = "raster-structural-v1";
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    pub max_input_bytes: u64,
    pub max_image_pixels: u64,
    pub max_decoded_bytes: u64,
    pub max_chunk_count: u32,
    pub max_metadata_bytes: u64,
}
impl Limits {
    pub fn valid(self) -> bool {
        self.max_input_bytes > 0
            && self.max_input_bytes <= 32 << 20
            && self.max_image_pixels > 0
            && self.max_image_pixels <= 8_000_000
            && self.max_decoded_bytes > 0
            && self.max_decoded_bytes <= 32 << 20
            && (3..=4096).contains(&self.max_chunk_count)
            && self.max_metadata_bytes > 0
            && self.max_metadata_bytes <= 65536
    }
    pub fn dimensions(self, w: u32, h: u32) -> Result<()> {
        codec::dimensions(w, h)?;
        let count = u64::from(w) * u64::from(h);
        if count > self.max_image_pixels
            || count
                .checked_mul(4)
                .is_none_or(|n| n > self.max_decoded_bytes)
        {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InspectionCommand {
    pub inspection_profile: String,
    pub storage_root: PathBuf,
    pub input_path: PathBuf,
    pub input_sha256: String,
    pub expected_size: u64,
    pub expected_mime: String,
    pub policy_version: String,
    pub limits: Limits,
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub source_mime: String,
    pub native_decoder: &'static str,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub normalized_width: Option<u32>,
    pub normalized_height: Option<u32>,
    pub orientation: Option<u8>,
    pub has_alpha: Option<bool>,
    pub channels: Option<u8>,
    pub container_units: u32,
    pub metadata_bytes: u64,
    pub decoded_bytes: u64,
    pub decoded_pixel_sha256: Option<String>,
    pub complete_decode_verified: bool,
    pub container_bounds_verified: bool,
    pub png_chunk_crcs_verified: bool,
    pub malware_assessment: &'static str,
    pub ready_for_execution: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub profile: &'static str,
    pub parser_key: &'static str,
    pub parser_version: &'static str,
    pub policy_version: String,
    pub state: &'static str,
    pub signature_risk_state: &'static str,
    pub input_sha256: String,
    pub observed_size_bytes: u64,
    pub observed_mime_type: String,
    pub failure_code: Option<&'static str>,
    pub structural_manifest: Manifest,
    pub malware_assessment: &'static str,
    pub ready_for_execution: bool,
}

fn invalid() -> Failure {
    Failure("INVALID_IMAGE")
}
fn unit(m: &mut Manifest, c: Limits, size: usize, metadata: bool) -> Result<()> {
    m.container_units = m
        .container_units
        .checked_add(1)
        .ok_or(Failure("IMAGE_TOO_LARGE"))?;
    if m.container_units > c.max_chunk_count {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    if metadata {
        m.metadata_bytes = m
            .metadata_bytes
            .checked_add(size as u64)
            .ok_or(Failure("IMAGE_TOO_LARGE"))?;
        if m.metadata_bytes > c.max_metadata_bytes {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
    }
    Ok(())
}
fn crc(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ ((0u32.wrapping_sub(crc & 1)) & 0xedb8_8320);
        }
    }
    !crc
}
fn png(bytes: &[u8], m: &mut Manifest, c: Limits) -> Result<()> {
    let mut cursor = 8usize;
    let mut header = false;
    let mut data = false;
    let mut ended = false;
    while cursor < bytes.len() {
        let chunk = bytes.get(cursor..cursor + 8).ok_or_else(invalid)?;
        let size = u32::from_be_bytes(chunk[..4].try_into().map_err(|_| invalid())?) as usize;
        let end = cursor
            .checked_add(12)
            .and_then(|n| n.checked_add(size))
            .filter(|n| *n <= bytes.len())
            .ok_or_else(invalid)?;
        let kind = &chunk[4..];
        unit(
            m,
            c,
            size,
            !matches!(kind, b"IDAT" | b"IHDR" | b"IEND" | b"PLTE" | b"tRNS"),
        )?;
        let expected = u32::from_be_bytes(bytes[end - 4..end].try_into().map_err(|_| invalid())?);
        if crc(&bytes[cursor + 4..end - 4]) != expected {
            return Err(Failure("RASTER_PNG_CRC_INVALID"));
        }
        if !header && kind != b"IHDR" {
            return Err(invalid());
        }
        match kind {
            b"IHDR" => {
                if header || size != 13 {
                    return Err(invalid());
                }
                header = true;
                c.dimensions(
                    u32::from_be_bytes(
                        bytes[cursor + 8..cursor + 12]
                            .try_into()
                            .map_err(|_| invalid())?,
                    ),
                    u32::from_be_bytes(
                        bytes[cursor + 12..cursor + 16]
                            .try_into()
                            .map_err(|_| invalid())?,
                    ),
                )?;
            }
            b"IDAT" => data = true,
            b"IEND" => {
                if size != 0 || !data || end != bytes.len() {
                    return Err(invalid());
                }
                ended = true;
            }
            b"acTL" => {
                if size != 8 {
                    return Err(invalid());
                }
                let count = u32::from_be_bytes(
                    bytes[cursor + 8..cursor + 12]
                        .try_into()
                        .map_err(|_| invalid())?,
                );
                if count != 1 {
                    return Err(Failure("ANIMATED_IMAGE_UNSUPPORTED"));
                }
            }
            b"PLTE" | b"tRNS" => {}
            _ => {
                if kind[0] & 32 == 0 {
                    return Err(Failure("UNSUPPORTED_IMAGE_TYPE"));
                }
            }
        }
        cursor = end;
    }
    if !header || !data || !ended {
        return Err(invalid());
    }
    m.png_chunk_crcs_verified = true;
    Ok(())
}
fn jpeg(bytes: &[u8], m: &mut Manifest, c: Limits) -> Result<()> {
    if bytes.get(..2) != Some(b"\xff\xd8") {
        return Err(invalid());
    }
    let mut cursor = 2usize;
    let mut entropy = false;
    while cursor < bytes.len() {
        if entropy {
            while cursor < bytes.len() && bytes[cursor] != 255 {
                cursor += 1;
            }
        }
        if bytes.get(cursor) != Some(&255) {
            return Err(invalid());
        }
        while bytes.get(cursor) == Some(&255) {
            cursor += 1;
        }
        let marker = *bytes.get(cursor).ok_or_else(invalid)?;
        cursor += 1;
        if entropy && (marker == 0 || (0xd0..=0xd7).contains(&marker)) {
            continue;
        }
        entropy = false;
        if marker == 0xd9 {
            unit(m, c, 0, false)?;
            return if cursor == bytes.len() {
                Ok(())
            } else {
                Err(invalid())
            };
        }
        if marker == 0xd8 || marker == 0 {
            return Err(invalid());
        }
        if marker == 1 || (0xd0..=0xd7).contains(&marker) {
            unit(m, c, 0, false)?;
            continue;
        }
        let pair = bytes.get(cursor..cursor + 2).ok_or_else(invalid)?;
        let size = u16::from_be_bytes([pair[0], pair[1]]) as usize;
        if size < 2 {
            return Err(invalid());
        }
        let end = cursor
            .checked_add(size)
            .filter(|n| *n <= bytes.len())
            .ok_or_else(invalid)?;
        unit(
            m,
            c,
            size - 2,
            (0xe0..=0xef).contains(&marker) || marker == 0xfe,
        )?;
        entropy = marker == 0xda;
        cursor = end;
    }
    Err(invalid())
}
fn webp(bytes: &[u8], m: &mut Manifest, c: Limits) -> Result<()> {
    if bytes.len() < 12
        || &bytes[..4] != b"RIFF"
        || &bytes[8..12] != b"WEBP"
        || u32::from_le_bytes(bytes[4..8].try_into().map_err(|_| invalid())?) as usize + 8
            != bytes.len()
    {
        return Err(invalid());
    }
    let mut cursor = 12usize;
    let mut frames = 0;
    while cursor < bytes.len() {
        let chunk = bytes.get(cursor..cursor + 8).ok_or_else(invalid)?;
        let size = u32::from_le_bytes(chunk[4..].try_into().map_err(|_| invalid())?) as usize;
        let kind = &chunk[..4];
        unit(m, c, size, matches!(kind, b"ICCP" | b"EXIF" | b"XMP "))?;
        if kind == b"ANMF" {
            frames += 1;
            if frames > 1 {
                return Err(Failure("ANIMATED_IMAGE_UNSUPPORTED"));
            }
        }
        cursor = cursor
            .checked_add(8)
            .and_then(|n| n.checked_add(size))
            .and_then(|n| n.checked_add(size & 1))
            .filter(|n| *n <= bytes.len())
            .ok_or_else(invalid)?;
    }
    Ok(())
}
fn avif_boxes(bytes: &[u8], m: &mut Manifest, c: Limits, depth: u32) -> Result<()> {
    if depth > 32 {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let head = bytes.get(cursor..cursor + 8).ok_or_else(invalid)?;
        let mut size = u64::from(u32::from_be_bytes(
            head[..4].try_into().map_err(|_| invalid())?,
        ));
        let kind = &head[4..];
        let mut header = 8;
        if size == 1 {
            size = u64::from_be_bytes(
                bytes
                    .get(cursor + 8..cursor + 16)
                    .ok_or_else(invalid)?
                    .try_into()
                    .map_err(|_| invalid())?,
            );
            header = 16;
        }
        if size == 0 {
            size = (bytes.len() - cursor) as u64;
        }
        let end = cursor
            .checked_add(usize::try_from(size).map_err(|_| invalid())?)
            .filter(|n| *n <= bytes.len() && *n >= cursor + header)
            .ok_or_else(invalid)?;
        let nested = matches!(
            kind,
            b"meta" | b"iprp" | b"ipco" | b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"dinf"
        );
        unit(
            m,
            c,
            if nested { 0 } else { end - cursor - header },
            !nested && kind != b"mdat",
        )?;
        if nested {
            let skip = if kind == b"meta" { 4 } else { 0 };
            let start = cursor + header + skip;
            if start > end {
                return Err(invalid());
            }
            avif_boxes(&bytes[start..end], m, c, depth + 1)?;
        }
        cursor = end;
    }
    Ok(())
}
fn tiff(bytes: &[u8], m: &mut Manifest, c: Limits) -> Result<()> {
    let little = match bytes.get(..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return Err(invalid()),
    };
    let read = |offset: usize, width: usize| -> Result<u64> {
        let value = bytes
            .get(offset..offset.checked_add(width).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        let mut n = 0u64;
        if little {
            for (shift, v) in value.iter().enumerate() {
                n |= u64::from(*v) << (shift * 8);
            }
        } else {
            for v in value {
                n = (n << 8) | u64::from(*v);
            }
        }
        Ok(n)
    };
    let magic = read(2, 2)?;
    let big = magic == 43;
    if magic != 42 && !big {
        return Err(invalid());
    }
    if big && (read(4, 2)? != 8 || read(6, 2)? != 0) {
        return Err(invalid());
    }
    let offset_width = if big { 8 } else { 4 };
    let count_width = if big { 8 } else { 2 };
    let entry_width = if big { 20 } else { 12 };
    let mut pending = vec![read(if big { 8 } else { 4 }, offset_width)?];
    let mut seen = BTreeSet::new();
    while let Some(offset) = pending.pop() {
        if offset == 0 {
            continue;
        }
        if !seen.insert(offset) {
            return Err(invalid());
        }
        let offset = usize::try_from(offset).map_err(|_| invalid())?;
        let count = read(offset, count_width)?;
        if count > u64::from(c.max_chunk_count) {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        let start = offset.checked_add(count_width).ok_or_else(invalid)?;
        let end = start
            .checked_add(
                (count as usize)
                    .checked_mul(entry_width)
                    .ok_or_else(invalid)?,
            )
            .ok_or_else(invalid)?;
        if end
            .checked_add(offset_width)
            .is_none_or(|n| n > bytes.len())
        {
            return Err(invalid());
        }
        unit(m, c, count as usize * entry_width, false)?;
        for index in 0..count as usize {
            let entry = start + index * entry_width;
            let tag = read(entry, 2)?;
            let kind = read(entry + 2, 2)?;
            let amount = read(entry + 4, if big { 8 } else { 4 })?;
            let element = match kind {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 | 16 | 17 | 18 => 8,
                _ => return Err(Failure("UNSUPPORTED_IMAGE_TYPE")),
            };
            let length = amount
                .checked_mul(element)
                .ok_or(Failure("IMAGE_TOO_LARGE"))?;
            let value = entry + if big { 12 } else { 8 };
            let location = if length > offset_width as u64 {
                usize::try_from(read(value, offset_width)?).map_err(|_| invalid())?
            } else {
                value
            };
            let length = usize::try_from(length).map_err(|_| invalid())?;
            if location.checked_add(length).is_none_or(|n| n > bytes.len()) {
                return Err(invalid());
            }
            unit(
                m,
                c,
                length,
                matches!(tag, 270 | 271 | 272 | 305 | 306 | 315 | 700 | 34675 | 37510),
            )?;
            if matches!(tag, 330 | 34665 | 34853 | 40965) {
                if !matches!(kind, 4 | 13 | 16 | 18) || amount > u64::from(c.max_chunk_count) {
                    return Err(invalid());
                }
                for item in 0..amount as usize {
                    pending.push(read(location + item * element as usize, element as usize)?);
                }
                if pending.len() > c.max_chunk_count as usize {
                    return Err(Failure("IMAGE_TOO_LARGE"));
                }
            }
        }
        let next = read(end, offset_width)?;
        if next != 0 {
            return Err(Failure("ANIMATED_IMAGE_UNSUPPORTED"));
        }
    }
    Ok(())
}
pub fn inspect(command: InspectionCommand) -> Result<Report> {
    let c = command.limits;
    if command.inspection_profile != PROFILE
        || !c.valid()
        || command.expected_size == 0
        || command.expected_size > c.max_input_bytes
        || command.input_sha256.len() != 64
        || !command
            .input_sha256
            .bytes()
            .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
        || command.policy_version.is_empty()
        || command.policy_version.len() > 128
        || !command
            .policy_version
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"._:-".contains(&v))
    {
        return Err(Failure("INVALID_COMMAND"));
    }
    let expected_format = match command.expected_mime.as_str() {
        "image/jpeg" => "jpeg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/tiff" => "tiff",
        _ => return Err(Failure("INVALID_COMMAND")),
    };
    let root =
        fs::canonicalize(&command.storage_root).map_err(|_| Failure("INVALID_EXECUTION_PATH"))?;
    let input = managed(&command.input_path, &root)?;
    let bytes = snapshot(&input, c.max_input_bytes)?;
    if bytes.len() as u64 != command.expected_size || digest(&bytes) != command.input_sha256 {
        return Err(Failure("SOURCE_CHANGED"));
    }
    let mut report = Report {
        profile: PROFILE,
        parser_key: "rust-raster-structural-v1",
        parser_version: "0.1.0",
        policy_version: command.policy_version,
        state: "MALFORMED",
        signature_risk_state: "SIGNATURE_STATE_UNKNOWN",
        input_sha256: command.input_sha256.clone(),
        observed_size_bytes: command.expected_size,
        observed_mime_type: "application/octet-stream".into(),
        failure_code: None,
        malware_assessment: "NOT_PERFORMED",
        ready_for_execution: false,
        structural_manifest: Manifest {
            source_mime: command.expected_mime,
            native_decoder: codec::decoder_identity(expected_format),
            malware_assessment: "NOT_PERFORMED",
            ..Manifest::default()
        },
    };
    let decoded = (|| {
        let detected = image::guess_format(&bytes).map_err(|_| invalid())?;
        let format = codec::name(detected)?;
        report.observed_mime_type = mime(format).into();
        if format != expected_format {
            return Err(invalid());
        }
        match format {
            "png" => png(&bytes, &mut report.structural_manifest, c)?,
            "jpeg" => jpeg(&bytes, &mut report.structural_manifest, c)?,
            "webp" => webp(&bytes, &mut report.structural_manifest, c)?,
            "avif" => avif_boxes(&bytes, &mut report.structural_manifest, c, 0)?,
            "tiff" => tiff(&bytes, &mut report.structural_manifest, c)?,
            _ => return Err(invalid()),
        }
        report.structural_manifest.container_bounds_verified = true;
        codec::decode_bounded(
            &bytes,
            false,
            c.max_image_pixels,
            c.max_decoded_bytes,
            c.max_metadata_bytes,
        )
    })();
    match decoded {
        Ok(decoded) => {
            c.dimensions(decoded.pixels.width(), decoded.pixels.height())?;
            let m = &mut report.structural_manifest;
            m.width = Some(decoded.pixels.width());
            m.height = Some(decoded.pixels.height());
            m.normalized_width = Some(decoded.width);
            m.normalized_height = Some(decoded.height);
            m.orientation = Some(decoded.orientation);
            m.has_alpha = Some(decoded.has_alpha);
            m.channels = Some(4);
            m.decoded_bytes = decoded.pixels.as_raw().len() as u64;
            m.decoded_pixel_sha256 = Some(digest(decoded.pixels.as_raw()));
            m.complete_decode_verified = true;
            report.state = "VALID";
            report.signature_risk_state = "NO_SIGNATURE";
        }
        Err(Failure(code)) => {
            let (state, failure) = match code {
                "IMAGE_TOO_LARGE" => ("RESOURCE_LIMIT", "RASTER_RESOURCE_LIMIT"),
                "ANIMATED_IMAGE_UNSUPPORTED"
                | "UNSUPPORTED_IMAGE_TYPE"
                | "NATIVE_COLOR_PROFILE_PENDING"
                | "NATIVE_AVIF_COLOR_PENDING"
                | "NATIVE_AVIF_TRANSFORM_PENDING" => ("UNSUPPORTED", "RASTER_PROFILE_UNSUPPORTED"),
                "RASTER_PNG_CRC_INVALID" => ("MALFORMED", "RASTER_PNG_CRC_INVALID"),
                _ => ("MALFORMED", "RASTER_STRUCTURE_INVALID"),
            };
            report.state = state;
            report.failure_code = Some(failure);
        }
    }
    if digest(&snapshot(&input, c.max_input_bytes)?) != command.input_sha256 {
        return Err(Failure("SOURCE_CHANGED"));
    }
    Ok(report)
}
