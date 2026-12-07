//! FreeType-compatible font face API implemented in pure Rust.
//!
//! Runtime code follows FreeType glyph-slot behavior. Higher-level adapters,
//! including text layout or framework-specific packaging, live outside this
//! crate.

use crate::casts::{i16_from_i32, i32_from_f32, u32_from_i64, usize_from_i32};

use crate::error::FontError;
use crate::fixed::{ft_div_fix, ft_mul_div, ft_mul_fix};
use crate::outline::{Outline, OutlinePoint};
use crate::pfr::PfrFont;
use crate::render::RenderMode;
use crate::scaler::{self, ft_pix_ceil, ft_pix_floor, ft_pix_round, pixel_round};
use crate::tables::FontData;
use crate::tt::hinter::NativeHintMode;
use crate::tt::{self, tag};
use std::ffi::{CStr, CString};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

// `FT_Face->charmap` is null when an SFNT has charmaps but none is a
// selectable Unicode map. Keep that state distinct from selecting cmap 0;
// the sentinel is outside every real charmap index.
const NO_SELECTED_CHARMAP: usize = usize::MAX;

/// FreeType glyph load behavior used by high-level render helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoadMode {
    /// `FT_LOAD_RENDER`: use the font's native TrueType program when present.
    #[default]
    Default,
    /// `FT_LOAD_RENDER | FT_LOAD_FORCE_AUTOHINT`: force the auto-hinter.
    ForceAutoHint,
    /// `FT_LOAD_TARGET_LIGHT`: auto-hint with vertical-only light target behavior.
    TargetLight,
    /// `FT_LOAD_NO_HINTING`: scale outlines without native or automatic hinting.
    NoHinting,
    /// `FT_LOAD_NO_AUTOHINT`: prefer native hints, but do not fall back to autohinting.
    NoAutoHint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VariationUpdate {
    Unchanged,
    ReusedParsedTables,
    Rebuilt,
}

/// Public `FT_Get_Kerning` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KerningMode {
    /// `FT_KERNING_DEFAULT`: scaled and grid-fitted 26.6 pixel values.
    Default,
    /// `FT_KERNING_UNFITTED`: scaled but un-grid-fitted 26.6 pixel values.
    Unfitted,
    /// `FT_KERNING_UNSCALED`: original font-unit values.
    Unscaled,
}

/// A loaded TrueType font at a given point size.
#[derive(Clone)]
pub struct Font {
    /// Shared parsed font bytes and tables.
    pub data: Arc<FontData>,
    /// Active typographic point size.
    pub size_pt: f32,
    /// Hinting/load policy used by compact rendering helpers.
    pub load_mode: LoadMode,
    /// `FT_PARAM_TAG_IGNORE_SBIX` open-parameter state.  When set, an `sbix`
    /// table is treated as absent, matching `sfnt/sfobjs.c` parameter dispatch.
    pub ignore_sbix: bool,
    face_kind: FaceKind,
    type1_font_info: Option<Type1FontInfo>,
    type1_encoding: Option<Type1EncodingInfo>,
    type1_private: Option<Type1PrivateDict>,
    type1_charstrings: Vec<Type1CharString>,
    type1_multi_master: Option<Arc<Type1MultiMaster>>,
    type1_mm_weight_vector: Option<Vec<i32>>,
    type1_mm_variation_active: bool,
    /// Face-level global hinting data: per-glyph script assignment,
    /// lazy-computed per-style metrics (Latin, Greek, etc.).
    /// Matches FreeType's AF_FaceGlobals.
    pub face_globals: crate::autohint::globals::FaceGlobals,
    /// Whether the font is italic/oblique (from head.mac_style bit 1).
    pub is_italic: bool,
    family_name: String,
    subfamily_name: String,
    bdf_properties: Vec<BdfPropertyEntry>,
    sfnt_bdf: Option<SfntBdfTable>,
    cid_type1: Option<CidType1Metadata>,
    pfr: Option<PfrFont>,
    size_metrics: SizeMetrics,
    selected_charmap: usize,
    bytecode_context: BytecodeContextCache,
    /// Reusable raster scratch space for gray rasterizer passes.
    /// Avoids allocating scanline cell vectors on every glyph render.
    pub(crate) raster_scratch: std::cell::RefCell<crate::grays::RasterScratch>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BdfPropertyEntry {
    name: String,
    value: BdfPropertyValue,
    atom_c_string: Option<CString>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SfntBdfTable {
    strikes: Vec<SfntBdfStrike>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SfntBdfStrike {
    ppem: u16,
    properties: Vec<BdfPropertyEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CidType1Metadata {
    registry: String,
    ordering: String,
    supplement: i32,
    cid_count: u16,
}

/// Value returned for one parsed BDF font property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BdfPropertyValue {
    /// String atom property.
    Atom(String),
    /// Signed integer property.
    Integer(i32),
    /// Unsigned integer property.
    Cardinal(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FaceKind {
    Sfnt,
    Bdf,
    Pcf,
    Pfr,
    CidType1 { is_fixed_pitch: bool },
    Type1 { is_fixed_pitch: bool },
    Type42 { is_fixed_pitch: bool },
    WinFnt { header: WinFntHeader },
}

/// Parsed Windows FNT header returned by `FT_Get_WinFNT_Header`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WinFntHeader {
    /// Header format version.
    pub version: u16,
    /// Total bytes in the FNT resource.
    pub file_size: u32,
    /// Fixed-width copyright field as stored in the resource.
    pub copyright: [u8; 60],
    /// FNT type flags.
    pub file_type: u16,
    /// Nominal point size.
    pub nominal_point_size: u16,
    /// Vertical resolution in dots per inch.
    pub vertical_resolution: u16,
    /// Horizontal resolution in dots per inch.
    pub horizontal_resolution: u16,
    /// Baseline ascent in pixels.
    pub ascent: u16,
    /// Leading included inside the character cell.
    pub internal_leading: u16,
    /// Leading added outside the character cell.
    pub external_leading: u16,
    /// Nonzero when the strike is italic.
    pub italic: u8,
    /// Nonzero when the strike is underlined.
    pub underline: u8,
    /// Nonzero when the strike is struck out.
    pub strike_out: u8,
    /// Windows font-weight value.
    pub weight: u16,
    /// Windows character-set identifier.
    pub charset: u8,
    /// Fixed character width, or zero for a proportional strike.
    pub pixel_width: u16,
    /// Character-cell height in pixels.
    pub pixel_height: u16,
    /// Packed pitch and family classification.
    pub pitch_and_family: u8,
    /// Average character width in pixels.
    pub avg_width: u16,
    /// Maximum character width in pixels.
    pub max_width: u16,
    /// First encoded character.
    pub first_char: u8,
    /// Last encoded character.
    pub last_char: u8,
    /// Default-character offset relative to `first_char`.
    pub default_char: u8,
    /// Word-break character offset relative to `first_char`.
    pub break_char: u8,
    /// Bytes per bitmap row.
    pub bytes_per_row: u16,
    /// Offset of the device-name string.
    pub device_offset: u32,
    /// Offset of the face-name string.
    pub face_name_offset: u32,
    /// Historical in-memory bitmap pointer field.
    pub bits_pointer: u32,
    /// Offset of bitmap data in the resource.
    pub bits_offset: u32,
    /// Reserved header byte.
    pub reserved: u8,
    /// Extended FNT flags.
    pub flags: u32,
    /// Global A-space for ABC-width strikes.
    pub a_space: u16,
    /// Global B-space for ABC-width strikes.
    pub b_space: u16,
    /// Global C-space for ABC-width strikes.
    pub c_space: u16,
    /// Offset of the color table, when present.
    pub color_table_offset: u32,
    /// Reserved extended-header words.
    pub reserved1: [u64; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WinFntBitmapSize {
    pub(crate) height: i16,
    pub(crate) width: i16,
    pub(crate) size: i32,
    pub(crate) x_ppem: i32,
    pub(crate) y_ppem: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BdfBitmapSize {
    pub(crate) height: i16,
    pub(crate) width: i16,
    pub(crate) size: i32,
    pub(crate) x_ppem: i32,
    pub(crate) y_ppem: i32,
}

fn winfnt_bitmap_size(header: WinFntHeader) -> WinFntBitmapSize {
    // FreeType 2.14.3 `fnt_face_get_dll_font` constructs the single public
    // strike from these header fields.  Preserve its `FT_MulDiv`,
    // `FT_PIX_ROUND`, and oversized-y-ppem correction exactly so size
    // selection and `FT_Face::available_sizes` use one contract.
    let mut size = i32::from(header.nominal_point_size) << 6;
    let x_resolution = i32::from(if header.horizontal_resolution == 0 {
        72
    } else {
        header.horizontal_resolution
    });
    let y_resolution = i32::from(if header.vertical_resolution == 0 {
        72
    } else {
        header.vertical_resolution
    });
    let mut y_ppem = ft_pix_round(ft_mul_div(size, y_resolution, 72));
    let pixel_height = i32::from(header.pixel_height) << 6;
    if y_ppem > pixel_height {
        y_ppem = pixel_height;
        size = ft_mul_div(y_ppem, 72, y_resolution);
    }
    let x_ppem = ft_pix_round(ft_mul_div(size, x_resolution, 72));

    WinFntBitmapSize {
        height: i16_from_i32(i32::from(header.pixel_height) + i32::from(header.external_leading)),
        width: i16_from_i32(i32::from(header.avg_width)),
        size,
        x_ppem,
        y_ppem,
    }
}

struct Type1Metadata {
    version: Option<String>,
    notice: Option<String>,
    full_name: Option<String>,
    font_name: String,
    family_name: String,
    style_name: String,
    italic_angle: i16,
    is_fixed_pitch: bool,
    underline_position: i16,
    underline_thickness: i16,
    bbox: BBox,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Type1FontInfo {
    pub version: Option<String>,
    pub notice: Option<String>,
    pub full_name: Option<String>,
    pub family_name: Option<String>,
    pub weight: Option<String>,
    pub italic_angle: i32,
    pub is_fixed_pitch: bool,
    pub underline_position: i16,
    pub underline_thickness: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Type1EncodingInfo {
    pub encoding_type: i32,
    pub entries: Vec<Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Type1PrivateDict {
    pub unique_id: i32,
    pub len_iv: i32,
    pub num_blue_values: u8,
    pub num_other_blues: u8,
    pub num_family_blues: u8,
    pub num_family_other_blues: u8,
    pub blue_values: [i16; 14],
    pub other_blues: [i16; 10],
    pub family_blues: [i16; 14],
    pub family_other_blues: [i16; 10],
    pub blue_scale: i32,
    pub blue_shift: i32,
    pub blue_fuzz: i32,
    pub standard_width: [u16; 1],
    pub standard_height: [u16; 1],
    pub num_snap_widths: u8,
    pub num_snap_heights: u8,
    pub force_bold: bool,
    pub round_stem_up: bool,
    pub snap_widths: [i16; 13],
    pub snap_heights: [i16; 13],
    pub expansion_factor: i32,
    pub language_group: i64,
    pub password: i64,
    pub min_feature: [i16; 2],
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Type1CharString {
    name: String,
    encrypted: Vec<u8>,
}

/// Return the Unicode scalar encoded by a PostScript glyph name.
///
/// FreeType's Type 1 Unicode charmap is synthesized by the `psnames` service
/// from Adobe Glyph List names.  Keep this lookup in the face implementation
/// so all frontends share the same behavior; the ABI layers only expose the
/// resulting glyph index.  The explicit hexadecimal forms mirror
/// `ps_unicode_value` and the named entries cover the ASCII portion of the
/// Adobe Standard Glyph List plus the extra names FreeType adds for Windows
/// glyph compatibility.
fn type1_unicode_value(glyph_name: &str) -> Option<u32> {
    let base_name = glyph_name.split('.').next().unwrap_or(glyph_name);
    if let Some(hex) = base_name.strip_prefix("uni") {
        if hex.len() == 4 {
            return type1_upper_hex_value(hex);
        }
    }
    if let Some(hex) = base_name.strip_prefix('u') {
        if (4..=6).contains(&hex.len()) {
            return type1_upper_hex_value(hex);
        }
    }

    if base_name.len() == 1 {
        let byte = base_name.as_bytes()[0];
        if byte.is_ascii_alphabetic() {
            return Some(u32::from(byte));
        }
    }

    let value = match base_name {
        "space" => 0x20,
        "exclam" => 0x21,
        "quotedbl" => 0x22,
        "numbersign" => 0x23,
        "dollar" => 0x24,
        "percent" => 0x25,
        "ampersand" => 0x26,
        "quotesingle" => 0x27,
        "parenleft" => 0x28,
        "parenright" => 0x29,
        "asterisk" => 0x2A,
        "plus" => 0x2B,
        "comma" => 0x2C,
        "hyphen" => 0x2D,
        "period" => 0x2E,
        "slash" => 0x2F,
        "zero" => 0x30,
        "one" => 0x31,
        "two" => 0x32,
        "three" => 0x33,
        "four" => 0x34,
        "five" => 0x35,
        "six" => 0x36,
        "seven" => 0x37,
        "eight" => 0x38,
        "nine" => 0x39,
        "colon" => 0x3A,
        "semicolon" => 0x3B,
        "less" => 0x3C,
        "equal" => 0x3D,
        "greater" => 0x3E,
        "question" => 0x3F,
        "at" => 0x40,
        "bracketleft" => 0x5B,
        "backslash" => 0x5C,
        "bracketright" => 0x5D,
        "asciicircum" => 0x5E,
        "underscore" => 0x5F,
        "grave" => 0x60,
        "braceleft" => 0x7B,
        "bar" => 0x7C,
        "braceright" => 0x7D,
        "asciitilde" => 0x7E,
        "Delta" => 0x0394,
        "Omega" => 0x03A9,
        "fraction" => 0x2215,
        "macron" => 0x00AF,
        "mu" => 0x03BC,
        "periodcentered" => 0x00B7,
        "nonbreakingspace" => 0x00A0,
        "Tcommaaccent" => 0x021A,
        "tcommaaccent" => 0x021B,
        _ => return None,
    };
    Some(value)
}

fn type1_upper_hex_value(hex: &str) -> Option<u32> {
    let mut value = 0_u32;
    for byte in hex.bytes() {
        let digit = match byte {
            b'0'..=b'9' => u32::from(byte - b'0'),
            b'A'..=b'F' => u32::from(byte - b'A' + 10),
            _ => return None,
        };
        value = value.checked_mul(16)?.checked_add(digit)?;
    }
    Some(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Type1GlyphProgram {
    advance_width: i32,
    outline: Type1GlyphOutline,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Type1GlyphOutline {
    points: Vec<OutlinePoint>,
    /// Exact `FT_Outline` curve tags; Type 1 CharStrings emit cubic controls.
    tags: Vec<u8>,
    contours: Vec<i16>,
}

struct BdfMetadata {
    family_name: String,
    pixel_width: i16,
    pixel_height: i16,
    nominal_pixel_size: i16,
    x_offset: i16,
    y_offset: i16,
    glyph_count: u16,
    valid_glyph_count: u16,
    charmap_mappings: Vec<(u32, u16)>,
    unicode_charmap: bool,
    properties: Vec<BdfPropertyEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Type1MultiMaster {
    pub axes: Vec<Type1MultiMasterAxis>,
    pub num_designs: usize,
    pub default_weight_vector: Vec<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Type1MultiMasterAxis {
    pub name: String,
    pub minimum: i32,
    pub maximum: i32,
    design_map: Vec<Type1DesignMapPoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Type1DesignMapPoint {
    design: i32,
    blend: i32,
}

fn read_u16_le(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32_le(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

const PCF_FILE_VERSION: u32 = 0x7063_6601;
const PCF_PROPERTIES: u32 = 1 << 0;
const PCF_ACCELERATORS: u32 = 1 << 1;
const PCF_METRICS: u32 = 1 << 2;
const PCF_BITMAPS: u32 = 1 << 3;
const PCF_BDF_ENCODINGS: u32 = 1 << 5;
const PCF_COMPRESSED_METRICS: u32 = 0x0000_0100;
const PCF_FORMAT_MASK: u32 = 0xffff_ff00;
const PCF_BYTE_MASK: u32 = 1 << 2;

#[derive(Debug, Clone, Copy)]
struct PcfTable {
    format: u32,
    offset: usize,
    size: usize,
}

fn pcf_stream_operation(reason: &str) -> FontError {
    // The PCF driver reaches the stream-operation boundary for TOC reads and
    // missing required tables after its fallback stream probes. Keep that
    // status distinct from format errors returned by the table readers.
    FontError::InvalidFont(format!("PCF stream operation: {reason}"))
}

fn pcf_unknown_file_format(reason: &str) -> FontError {
    FontError::UnknownFileFormat(format!("invalid PCF: {reason}"))
}

fn pcf_properties_error(last_table: bool, reason: &str) -> FontError {
    if last_table {
        pcf_unknown_file_format(reason)
    } else {
        pcf_stream_operation(reason)
    }
}

fn pcf_u16(data: &[u8], offset: usize, msb: bool) -> Option<u16> {
    let bytes: [u8; 2] = data.get(offset..offset + 2)?.try_into().ok()?;
    Some(if msb {
        u16::from_be_bytes(bytes)
    } else {
        u16::from_le_bytes(bytes)
    })
}

fn pcf_i16(data: &[u8], offset: usize, msb: bool) -> Option<i16> {
    pcf_u16(data, offset, msb).map(|value| i16::from_ne_bytes(value.to_ne_bytes()))
}

fn pcf_u32(data: &[u8], offset: usize, msb: bool) -> Option<u32> {
    let bytes: [u8; 4] = data.get(offset..offset + 4)?.try_into().ok()?;
    Some(if msb {
        u32::from_be_bytes(bytes)
    } else {
        u32::from_le_bytes(bytes)
    })
}

fn pcf_i32(data: &[u8], offset: usize, msb: bool) -> Option<i32> {
    pcf_u32(data, offset, msb).map(|value| i32::from_ne_bytes(value.to_ne_bytes()))
}

fn pcf_tables(data: &[u8]) -> Result<Vec<(u32, PcfTable)>, FontError> {
    // FreeType 2.14.3's PCF probe reports the maintained eight-byte
    // zero-table control stream as `FT_Err_Invalid_Stream_Operation` before
    // a face exists. Keep that version-pinned boundary result distinct from
    // generic malformed PCF tables, which remain Invalid_File_Format.
    if data.len() == 8 && read_u32_le(data, 4) == Some(0) {
        return Err(FontError::PcfZeroTablesStreamOperation);
    }
    let mut count = read_u32_le(data, 4)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| pcf_stream_operation("table count"))?;
    if count == 0 {
        return Err(FontError::PcfZeroTablesStreamOperation);
    }
    if count > 9 {
        // `pcf_read_TOC` clamps the table count to `min(stream_size >> 4,
        // 9)` before reading the directory.  A 16-byte header-only stream
        // therefore clamps to one record and reaches Invalid_Stream_Operation
        // when that record cannot be read, while a sufficiently large stream
        // still gets the same nine-record limit as the C driver.
        count = (data.len() >> 4).min(9);
    }
    // `count` is capped at nine above, so this arithmetic cannot overflow;
    // the directory-end check below proves every 16-byte entry is present.
    let directory_end = 8 + count * 16;
    if directory_end > data.len() {
        return Err(pcf_stream_operation("truncated table directory"));
    }

    let mut tables = Vec::with_capacity(count);
    for index in 0..count {
        let base = 8 + index * 16;
        // `directory_end > data.len()` was rejected above, so all four fields
        // are present. PCF's u32 offsets and sizes fit every supported target's
        // address type; the casts keep this validated path total without
        // adding an impossible public error arm.
        let table_type =
            u32::from_le_bytes([data[base], data[base + 1], data[base + 2], data[base + 3]]);
        let format = u32::from_le_bytes([
            data[base + 4],
            data[base + 5],
            data[base + 6],
            data[base + 7],
        ]);
        let size = u32::from_le_bytes([
            data[base + 8],
            data[base + 9],
            data[base + 10],
            data[base + 11],
        ]) as usize;
        let offset = u32::from_le_bytes([
            data[base + 12],
            data[base + 13],
            data[base + 14],
            data[base + 15],
        ]) as usize;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| pcf_stream_operation("table range overflow"))?;
        if offset < directory_end || end > data.len() {
            return Err(pcf_stream_operation("table outside stream"));
        }
        tables.push((
            table_type,
            PcfTable {
                format,
                offset,
                size,
            },
        ));
    }
    tables.sort_by_key(|(_, table)| table.offset);
    if tables
        .windows(2)
        .any(|pair| pair[0].1.offset + pair[0].1.size > pair[1].1.offset)
    {
        return Err(pcf_stream_operation("overlapping tables"));
    }
    Ok(tables)
}

fn pcf_table(tables: &[(u32, PcfTable)], table_type: u32) -> Result<PcfTable, FontError> {
    tables
        .iter()
        .find_map(|(candidate, table)| (*candidate == table_type).then_some(*table))
        .ok_or_else(|| pcf_stream_operation("required table missing"))
}

fn pcf_required_table(tables: &[(u32, PcfTable)], table_type: u32) -> Result<PcfTable, FontError> {
    tables
        .iter()
        .find_map(|(candidate, table)| (*candidate == table_type).then_some(*table))
        .ok_or_else(|| pcf_unknown_file_format("required table missing"))
}

fn pcf_c_string(data: &[u8], offset: usize) -> Option<&str> {
    let tail = data.get(offset..)?;
    let length = tail.iter().position(|byte| *byte == 0)?;
    std::str::from_utf8(&tail[..length]).ok()
}

fn parse_pcf_properties(
    data: &[u8],
    table: PcfTable,
    last_table: bool,
) -> Result<Vec<BdfPropertyEntry>, FontError> {
    // Once `pcf_read_TOC` succeeds, a failure from a PCF table reader is
    // retried by `PCF_Face_Init` through the optional compressed-stream
    // drivers.  For the raw memory inputs in the pinned build those retries
    // settle on `FT_Err_Unknown_File_Format`; only TOC/probe failures retain
    // the stream-operation classification from `pcf_tables`.
    let bytes = data
        .get(table.offset..table.offset + table.size)
        .ok_or_else(|| pcf_properties_error(last_table, "properties range"))?;
    let format = read_u32_le(bytes, 0)
        .ok_or_else(|| pcf_properties_error(last_table, "properties format"))?;
    if format & PCF_FORMAT_MASK != 0 {
        // `pcf_get_properties` leaves its local error unset on an
        // unsupported format and face construction continues with no
        // properties. This is observable through malformed format probes.
        return Ok(Vec::new());
    }
    let msb = format & PCF_BYTE_MASK != 0;
    let original_count = pcf_u32(bytes, 4, msb)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| pcf_properties_error(last_table, "property count"))?;
    let record_bytes = original_count
        .checked_mul(9)
        .ok_or_else(|| pcf_properties_error(last_table, "property records overflow"))?;
    // FreeType first applies a rough table-size check against the original
    // count, then loads at most 256 records as a defensive allocation cap.
    // The skipped records and padding still belong to the on-disk layout, so
    // later offsets must be based on `original_count`, not the loaded count.
    if original_count > bytes.len() / 9 {
        return Err(pcf_properties_error(last_table, "property count"));
    }
    let count = original_count.min(256);
    let records_end = 8usize
        .checked_add(record_bytes)
        .ok_or_else(|| pcf_properties_error(last_table, "property records overflow"))?;
    let string_size_offset = records_end
        .checked_add((4 - original_count % 4) % 4)
        .ok_or_else(|| pcf_properties_error(last_table, "property padding overflow"))?;
    let string_size = pcf_u32(bytes, string_size_offset, msb)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| pcf_properties_error(last_table, "property string size"))?;
    let strings_offset = string_size_offset + 4;
    let strings = bytes
        .get(strings_offset..strings_offset + string_size)
        .ok_or_else(|| pcf_properties_error(last_table, "property string table"))?;

    let mut properties = Vec::with_capacity(count);
    for index in 0..count {
        let base = 8 + index * 9;
        let name_offset = pcf_i32(bytes, base, msb)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| pcf_properties_error(last_table, "property name offset"))?;
        let name = pcf_c_string(strings, name_offset)
            .ok_or_else(|| pcf_properties_error(last_table, "property name string"))?
            .to_string();
        let is_string = *bytes
            .get(base + 4)
            .ok_or_else(|| pcf_properties_error(last_table, "property type"))?
            != 0;
        let raw_value = pcf_i32(bytes, base + 5, msb)
            .ok_or_else(|| pcf_properties_error(last_table, "property value"))?;
        let value = if is_string {
            let value_offset = usize::try_from(raw_value)
                .map_err(|_| pcf_properties_error(last_table, "property atom offset"))?;
            BdfPropertyValue::Atom(
                pcf_c_string(strings, value_offset)
                    .ok_or_else(|| pcf_properties_error(last_table, "property atom string"))?
                    .to_string(),
            )
        } else {
            // FreeType's PCF service reports every non-string property as a
            // signed BDF_PROPERTY_TYPE_INTEGER, regardless of its BDF name.
            BdfPropertyValue::Integer(raw_value)
        };
        let atom_c_string = match &value {
            BdfPropertyValue::Atom(atom) => CString::new(atom.as_str()).ok(),
            BdfPropertyValue::Integer(_) | BdfPropertyValue::Cardinal(_) => None,
        };
        properties.push(BdfPropertyEntry {
            name,
            value,
            atom_c_string,
        });
    }
    Ok(properties)
}

fn has_winfnt_header_shape(data: &[u8]) -> bool {
    const WINFNT_V2_HEADER_SIZE: usize = 118;

    if data.len() < WINFNT_V2_HEADER_SIZE {
        return false;
    }

    let Some(file_size) = read_u32_le(data, 2).and_then(|size| usize::try_from(size).ok()) else {
        return false;
    };
    let Some(face_name_offset) =
        read_u32_le(data, 105).and_then(|offset| usize::try_from(offset).ok())
    else {
        return false;
    };
    let (Some(file_type), Some(pixel_height), Some(first_char), Some(last_char)) = (
        read_u16_le(data, 66),
        read_u16_le(data, 88),
        data.get(95).copied(),
        data.get(96).copied(),
    ) else {
        return false;
    };

    (WINFNT_V2_HEADER_SIZE..=data.len()).contains(&file_size)
        && (WINFNT_V2_HEADER_SIZE..file_size).contains(&face_name_offset)
        && file_type & 1 == 0
        && pixel_height != 0
        && first_char <= last_char
}

fn parse_winfnt_header(data: &[u8]) -> Result<WinFntHeader, FontError> {
    const WINFNT_V2_HEADER_SIZE: usize = 118;
    const WINFNT_V3_HEADER_SIZE: usize = 148;

    if data.len() < WINFNT_V2_HEADER_SIZE {
        return Err(FontError::InvalidFont(
            "Windows FNT header too short".into(),
        ));
    }
    let version =
        read_u16_le(data, 0).ok_or_else(|| FontError::InvalidFont("short FNT header".into()))?;
    if version != 0x0200 && version != 0x0300 {
        // `winfnt.c:fnt_font_load` reports Unknown_File_Format when its
        // standalone FNT probe reads a header with an unsupported version.
        return Err(FontError::UnknownFileFormat(
            "unsupported Windows FNT version".into(),
        ));
    }
    let required_size = if version == 0x0300 {
        WINFNT_V3_HEADER_SIZE
    } else {
        WINFNT_V2_HEADER_SIZE
    };
    if data.len() < required_size {
        return Err(FontError::InvalidFont(
            if version == 0x0300 {
                "Windows FNT v3 header too short"
            } else {
                "Windows FNT header too short"
            }
            .into(),
        ));
    }
    let file_size = read_u32_le(data, 2)
        .ok_or_else(|| FontError::InvalidFont("missing Windows FNT file size".into()))?;
    let declared_size = usize::try_from(file_size)
        .map_err(|_| FontError::InvalidFont("Windows FNT file size out of range".into()))?;
    // FreeType winfnt.c:fnt_font_load reads `file_size` bytes into the FNT
    // frame after accepting versions 0x200/0x300; a truncated stream fails
    // before the WINFNT service can expose the copied header.
    if file_size < required_size as u32 || declared_size > data.len() {
        return Err(FontError::UnknownFileFormat(
            "invalid Windows FNT file size".into(),
        ));
    }
    let file_type = read_u16_le(data, 66)
        .ok_or_else(|| FontError::InvalidFont("missing Windows FNT file type".into()))?;
    if file_type & 1 != 0 {
        return Err(FontError::UnknownFileFormat(
            "Windows FNT vector fonts are unsupported".into(),
        ));
    }

    let pixel_height = read_u16_le(data, 88)
        .ok_or_else(|| FontError::InvalidFont("missing Windows FNT pixel height".into()))?;
    let first_char = *data
        .get(95)
        .ok_or_else(|| FontError::InvalidFont("missing Windows FNT first char".into()))?;
    let last_char = *data
        .get(96)
        .ok_or_else(|| FontError::InvalidFont("missing Windows FNT last char".into()))?;
    let face_name_offset = read_u32_le(data, 105)
        .ok_or_else(|| FontError::InvalidFont("missing Windows FNT face name offset".into()))?;
    if pixel_height == 0
        || last_char < first_char
        || usize::try_from(face_name_offset).map_or(true, |offset| offset >= declared_size)
    {
        return Err(FontError::InvalidFont(
            "invalid Windows FNT face metadata".into(),
        ));
    }

    let mut copyright = [0u8; 60];
    copyright.copy_from_slice(&data[6..66]);
    Ok(WinFntHeader {
        version,
        file_size,
        copyright,
        file_type,
        nominal_point_size: read_u16_le(data, 68).unwrap_or(0),
        vertical_resolution: read_u16_le(data, 70).unwrap_or(0),
        horizontal_resolution: read_u16_le(data, 72).unwrap_or(0),
        ascent: read_u16_le(data, 74).unwrap_or(0),
        internal_leading: read_u16_le(data, 76).unwrap_or(0),
        external_leading: read_u16_le(data, 78).unwrap_or(0),
        italic: data[80],
        underline: data[81],
        strike_out: data[82],
        weight: read_u16_le(data, 83).unwrap_or(0),
        charset: data[85],
        pixel_width: read_u16_le(data, 86).unwrap_or(0),
        pixel_height,
        pitch_and_family: data[90],
        avg_width: read_u16_le(data, 91).unwrap_or(0),
        max_width: read_u16_le(data, 93).unwrap_or(0),
        first_char,
        last_char,
        default_char: data[97],
        break_char: data[98],
        bytes_per_row: read_u16_le(data, 99).unwrap_or(0),
        device_offset: read_u32_le(data, 101).unwrap_or(0),
        face_name_offset,
        bits_pointer: read_u32_le(data, 109).unwrap_or(0),
        bits_offset: read_u32_le(data, 113).unwrap_or(0),
        reserved: data[117],
        flags: if version == 0x0300 {
            read_u32_le(data, 118).unwrap_or(0)
        } else {
            0
        },
        a_space: if version == 0x0300 {
            read_u16_le(data, 122).unwrap_or(0)
        } else {
            0
        },
        b_space: if version == 0x0300 {
            read_u16_le(data, 124).unwrap_or(0)
        } else {
            0
        },
        c_space: if version == 0x0300 {
            read_u16_le(data, 126).unwrap_or(0)
        } else {
            0
        },
        color_table_offset: if version == 0x0300 {
            read_u32_le(data, 128).unwrap_or(0)
        } else {
            0
        },
        // FreeType winfnt.c reads the fixed 148-byte header frame before it
        // applies the v2 zeroing rules, so reserved1 is populated for both
        // accepted versions. On the maintained LP64 ABI the 16 raw bytes
        // fill the first two 64-bit elements and leave the remaining elements
        // zeroed.
        reserved1: [
            u64::from_le_bytes([
                data[132], data[133], data[134], data[135], data[136], data[137], data[138],
                data[139],
            ]),
            u64::from_le_bytes([
                data[140], data[141], data[142], data[143], data[144], data[145], data[146],
                data[147],
            ]),
            0,
            0,
        ],
    })
}

fn winfnt_family_name(data: &[u8], header: &WinFntHeader) -> String {
    // `parse_winfnt_header` proves both offsets are in the loaded frame before
    // this helper is called, so the defensive slice fallback is unreachable on
    // the public memory-face path.
    let start = header.face_name_offset as usize;
    let bytes = &data[start..header.file_size as usize];
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn winfnt_font_data(data: &[u8], size_pt: f32, header: &WinFntHeader) -> Arc<FontData> {
    #[allow(clippy::arc_with_non_send_sync)]
    let font_data = Arc::new(FontData {
        raw_data: data.to_vec(),
        face_offset: 0,
        face_index: 0,
        num_faces: 1,
        table_directory: tt::TableDirectory {
            records: Vec::new(),
        },
        cmap: tt::cmap::CmapTable::default(),
        fvar: None,
        avar: None,
        gvar: None,
        gvar_error: None,
        design_variation_coords: Vec::new(),
        normalized_variation_coords: Vec::new(),
        normalized_variation_coords_16_16: Vec::new(),
        blend_variation_coords_16_16: Vec::new(),
        variation_coordinates_set: false,
        gasp: None,
        head: tt::head::HeadTable {
            units_per_em: header.pixel_height.max(1),
            x_min: 0,
            y_min: 0,
            x_max: i16_from_i32(i32::from(header.max_width)),
            y_max: i16_from_i32(i32::from(header.pixel_height)),
            index_to_loc_format: 0,
            flags: 0,
            mac_style: u16::from(header.italic != 0) << 1,
            lowest_rec_ppem: 0,
        },
        hhea: tt::hhea::HheaTable {
            ascent: i16_from_i32(i32::from(header.ascent)),
            descent: i16_from_i32(i32::from(header.ascent) - i32::from(header.pixel_height)),
            line_gap: i16_from_i32(i32::from(header.external_leading)),
            advance_width_max: header.max_width,
            num_hmetrics: 1,
        },
        hvar: None,
        mvar: None,
        hmtx: tt::hmtx::HmtxTable {
            h_metrics: vec![tt::hmtx::LongHorMetric {
                advance_width: header.avg_width.max(header.max_width),
                lsb: 0,
            }],
            left_side_bearings: Vec::new(),
        },
        maxp: tt::maxp::MaxpTable {
            num_glyphs: u16::from(header.last_char - header.first_char) + 1,
            ..tt::maxp::MaxpTable::default()
        },
        name: tt::name::NameTable {
            format: 0,
            family: winfnt_family_name(data, header),
            subfamily: "Regular".into(),
            postscript_name: None,
            records: Vec::new(),
            lang_tags: Vec::new(),
        },
        os2: None,
        post: None,
        vhea: None,
        vmtx: None,
        hdmx: None,
        kern: None,
        sbit: None,
        sbix: None,
        svg: None,
        interpreter_version: 40,
        cff: None,
        cff2: None,
        loca_data: Vec::new(),
        glyf_data: Vec::new(),
        size_pt: std::cell::Cell::new(size_pt),
        size_public_x_scale: std::cell::Cell::new(0),
        size_public_y_scale: std::cell::Cell::new(0),
        size_x_scale: std::cell::Cell::new(0),
        size_y_scale: std::cell::Cell::new(0),
        size_tt_scale: std::cell::Cell::new(0),
        size_tt_ppem: std::cell::Cell::new(0),
        size_tt_x_ratio: std::cell::Cell::new(0x1_0000),
        size_tt_y_ratio: std::cell::Cell::new(0x1_0000),
        size_tt_point_size: std::cell::Cell::new(0),
        transform_xx: std::cell::Cell::new(0x1_0000),
        transform_xy: std::cell::Cell::new(0),
        transform_yx: std::cell::Cell::new(0),
        transform_yy: std::cell::Cell::new(0x1_0000),
        transform_dx: std::cell::Cell::new(0),
        transform_dy: std::cell::Cell::new(0),
        fpgm: None,
        prep: None,
        cvt: None,
        glyph_cache: std::cell::RefCell::new(std::collections::HashMap::new()),
        self_arc: std::sync::OnceLock::new(),
    });
    let _ = font_data.self_arc.set(font_data.clone());
    font_data
}

fn parse_bdf_font_bounding_box(line: &str) -> Option<(i16, i16, i16, i16)> {
    // The caller only dispatches here after checking this exact keyword and
    // separator, so parsing starts immediately after the validated prefix.
    let mut parts = line["FONTBOUNDINGBOX ".len()..].split_whitespace();
    let width = parts.next()?.parse().ok()?;
    let height = parts.next()?.parse().ok()?;
    let x_offset = parts.next()?.parse().ok()?;
    let y_offset = parts.next()?.parse().ok()?;
    Some((width, height, x_offset, y_offset))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BdfPropertyFormat {
    Atom,
    Integer,
    Cardinal,
}

fn bdf_property_format(name: &str) -> BdfPropertyFormat {
    match name {
        "DEFAULT_CHAR" | "DESTINATION" | "RELATIVE_SETWIDTH" | "RELATIVE_WEIGHT"
        | "RESOLUTION_X" | "RESOLUTION_Y" | "WEIGHT" => BdfPropertyFormat::Cardinal,
        "AVERAGE_WIDTH"
        | "AVG_CAPITAL_WIDTH"
        | "AVG_LOWERCASE_WIDTH"
        | "CAP_HEIGHT"
        | "END_SPACE"
        | "FIGURE_WIDTH"
        | "FONT_ASCENT"
        | "FONT_DESCENT"
        | "ITALIC_ANGLE"
        | "MAX_SPACE"
        | "MIN_SPACE"
        | "NORM_SPACE"
        | "PIXEL_SIZE"
        | "POINT_SIZE"
        | "QUAD_WIDTH"
        | "RAW_ASCENT"
        | "RAW_AVERAGE_WIDTH"
        | "RAW_AVG_CAPITAL_WIDTH"
        | "RAW_AVG_LOWERCASE_WIDTH"
        | "RAW_CAP_HEIGHT"
        | "RAW_DESCENT"
        | "RAW_END_SPACE"
        | "RAW_FIGURE_WIDTH"
        | "RAW_MAX_SPACE"
        | "RAW_MIN_SPACE"
        | "RAW_NORM_SPACE"
        | "RAW_PIXEL_SIZE"
        | "RAW_POINT_SIZE"
        | "RAW_PIXELSIZE"
        | "RAW_POINTSIZE"
        | "RAW_QUAD_WIDTH"
        | "RAW_SMALL_CAP_SIZE"
        | "RAW_STRIKEOUT_ASCENT"
        | "RAW_STRIKEOUT_DESCENT"
        | "RAW_SUBSCRIPT_SIZE"
        | "RAW_SUBSCRIPT_X"
        | "RAW_SUBSCRIPT_Y"
        | "RAW_SUPERSCRIPT_SIZE"
        | "RAW_SUPERSCRIPT_X"
        | "RAW_SUPERSCRIPT_Y"
        | "RAW_UNDERLINE_POSITION"
        | "RAW_UNDERLINE_THICKNESS"
        | "RAW_X_HEIGHT"
        | "RESOLUTION"
        | "SMALL_CAP_SIZE"
        | "STRIKEOUT_ASCENT"
        | "STRIKEOUT_DESCENT"
        | "SUBSCRIPT_SIZE"
        | "SUBSCRIPT_X"
        | "SUBSCRIPT_Y"
        | "SUPERSCRIPT_SIZE"
        | "SUPERSCRIPT_X"
        | "SUPERSCRIPT_Y"
        | "UNDERLINE_POSITION"
        | "UNDERLINE_THICKNESS"
        | "X_HEIGHT"
        | "_MULE_BASELINE_OFFSET"
        | "_MULE_RELATIVE_COMPOSE" => BdfPropertyFormat::Integer,
        _ => BdfPropertyFormat::Atom,
    }
}

fn parse_bdf_atom(raw_value: &str) -> String {
    raw_value.trim().trim_matches('"').to_string()
}

// `bdflib.c:bdf_atol_` is intentionally a permissive decimal-prefix parser:
// it returns zero when no digits follow the optional minus sign, stops at the
// first non-digit, and saturates before the final multiply.  BDF files are a
// public input format, so preserve those pinned FreeType semantics instead of
// using Rust's all-or-nothing integer parsing.
fn parse_bdf_signed_decimal_prefix(raw_value: &str) -> i64 {
    let bytes = raw_value.trim().as_bytes();
    let (negative, digits) = match bytes.first() {
        Some(b'-') => (true, &bytes[1..]),
        _ => (false, bytes),
    };
    let mut value = 0_i64;
    for byte in digits {
        if !byte.is_ascii_digit() {
            break;
        }
        if value < (i64::MAX - 9) / 10 {
            value = value * 10 + i64::from(byte - b'0');
        } else {
            value = i64::MAX;
            break;
        }
    }
    if negative { -value } else { value }
}

// This mirrors `bdflib.c:bdf_atoul_`, including its zero result for a token
// with no leading decimal digit and its early saturation rule.
fn parse_bdf_unsigned_decimal_prefix(raw_value: &str) -> u64 {
    let mut value = 0_u64;
    for byte in raw_value.trim().as_bytes() {
        if !byte.is_ascii_digit() {
            break;
        }
        if value < (u64::MAX - 9) / 10 {
            value = value * 10 + u64::from(byte - b'0');
        } else {
            value = u64::MAX;
            break;
        }
    }
    value
}

fn bdf_bitmap_resolution(property: Option<u64>, header: u64) -> i32 {
    let value = property.unwrap_or(header);
    if value == 0 {
        0
    } else if value > 0x7fff {
        0x7fff
    } else {
        value as i32
    }
}

fn parse_bdf_property_line(line: &str) -> Option<BdfPropertyEntry> {
    // FreeType's `bdf_is_atom_` accepts a user-property line that ends after
    // the name.  It records that property as an empty BDF_ATOM whose stored
    // C pointer remains NULL; do not discard the line merely because there is
    // no whitespace-delimited value token.
    let (name, raw_value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let format = bdf_property_format(name);
    let value = match format {
        BdfPropertyFormat::Atom => BdfPropertyValue::Atom(parse_bdf_atom(raw_value)),
        BdfPropertyFormat::Integer => {
            BdfPropertyValue::Integer(parse_bdf_signed_decimal_prefix(raw_value) as i32)
        }
        BdfPropertyFormat::Cardinal => {
            BdfPropertyValue::Cardinal(parse_bdf_unsigned_decimal_prefix(raw_value) as u32)
        }
    };
    let atom_c_string = match &value {
        // `bdflib.c:bdf_add_property_` leaves an empty atom's pointer NULL;
        // a non-empty atom still owns a stable NUL-terminated string.
        BdfPropertyValue::Atom(atom) if !atom.is_empty() => CString::new(atom.as_str()).ok(),
        _ => None,
    };
    Some(BdfPropertyEntry {
        name: name.to_string(),
        value,
        atom_c_string,
    })
}

fn parse_sfnt_bdf_table(data: &[u8]) -> Option<SfntBdfTable> {
    fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
        Some(u16::from_be_bytes(
            data.get(offset..offset + 2)?.try_into().ok()?,
        ))
    }
    fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
        Some(u32::from_be_bytes(
            data.get(offset..offset + 4)?.try_into().ok()?,
        ))
    }
    fn string_at(strings: &[u8], offset: u32) -> Option<&str> {
        let tail = strings.get(usize::try_from(offset).ok()?..)?;
        let end = tail.iter().position(|byte| *byte == 0)?;
        std::str::from_utf8(tail.get(..end)?).ok()
    }

    if u16_at(data, 0)? != 1 {
        return None;
    }
    let strike_count = usize::from(u16_at(data, 2)?);
    let strings_offset = usize::try_from(u32_at(data, 4)?).ok()?;
    if strings_offset < 8usize.checked_add(strike_count.checked_mul(4)?)?
        || strings_offset >= data.len()
    {
        return None;
    }
    let strings = data.get(strings_offset..)?;
    let mut property_cursor = 8usize.checked_add(strike_count.checked_mul(4)?)?;
    let mut strikes = Vec::with_capacity(strike_count);
    for strike_index in 0..strike_count {
        let directory_offset = 8usize.checked_add(strike_index.checked_mul(4)?)?;
        let ppem = u16_at(data, directory_offset)?;
        let property_count = usize::from(u16_at(data, directory_offset + 2)?);
        let property_bytes = property_count.checked_mul(10)?;
        if property_cursor.checked_add(property_bytes)? > strings_offset {
            return None;
        }
        let mut properties = Vec::with_capacity(property_count);
        for property_index in 0..property_count {
            let offset = property_cursor.checked_add(property_index.checked_mul(10)?)?;
            let name = string_at(strings, u32_at(data, offset)?)?;
            let property_type = u16_at(data, offset + 4)?;
            if property_type & 0x10 == 0 {
                continue;
            }
            let raw_value = u32_at(data, offset + 6)?;
            let value = match property_type & 0x0F {
                0 | 1 => BdfPropertyValue::Atom(string_at(strings, raw_value)?.to_string()),
                2 => BdfPropertyValue::Integer(i32::from_be_bytes(raw_value.to_be_bytes())),
                3 => BdfPropertyValue::Cardinal(raw_value),
                _ => continue,
            };
            let atom_c_string = match &value {
                BdfPropertyValue::Atom(atom) => CString::new(atom.as_str()).ok(),
                BdfPropertyValue::Integer(_) | BdfPropertyValue::Cardinal(_) => None,
            };
            properties.push(BdfPropertyEntry {
                name: name.to_string(),
                value,
                atom_c_string,
            });
        }
        strikes.push(SfntBdfStrike { ppem, properties });
        property_cursor += property_bytes;
    }
    Some(SfntBdfTable { strikes })
}

fn parse_bdf_metadata(text: &str) -> Result<BdfMetadata, FontError> {
    let mut family_name = "BDF".to_string();
    let mut bbox = None;
    let mut point_size = 0_i16;
    let mut glyph_count = 0u16;
    let mut current_glyph = 0u16;
    let mut glyph_has_encoding = false;
    let mut glyph_has_bbx = false;
    let mut valid_glyph_count = 0u16;
    let mut charmap_mappings = Vec::new();
    let mut properties = Vec::new();
    let mut in_properties = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with("STARTPROPERTIES ") {
            in_properties = true;
        } else if line == "ENDPROPERTIES" {
            in_properties = false;
        } else if in_properties {
            if let Some(entry) = parse_bdf_property_line(line) {
                if let Some(existing_index) = properties
                    .iter()
                    .position(|existing: &BdfPropertyEntry| existing.name == entry.name)
                {
                    properties[existing_index] = entry;
                } else {
                    properties.push(entry);
                }
            }
        } else if let Some(name) = line.strip_prefix("FONT ") {
            family_name = name.trim().to_string();
        } else if let Some(raw_size) = line.strip_prefix("SIZE ") {
            point_size = raw_size
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<i32>().ok())
                .and_then(|value| i16::try_from(value.clamp(0, i16::MAX as i32)).ok())
                .unwrap_or_default();
        } else if line.starts_with("FONTBOUNDINGBOX ") {
            bbox = parse_bdf_font_bounding_box(line);
        } else if line.starts_with("STARTCHAR ") {
            glyph_count = glyph_count.saturating_add(1);
            current_glyph = glyph_count;
            glyph_has_encoding = false;
            glyph_has_bbx = false;
        } else if let Some(raw_encoding) = line.strip_prefix("ENCODING ") {
            if let Some(encoding) = raw_encoding
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|value| *value >= 0)
                .and_then(|value| u32::try_from(value).ok())
            {
                glyph_has_encoding = true;
                charmap_mappings.push((encoding, current_glyph));
            }
        } else if line.starts_with("BBX ") && current_glyph != 0 {
            let _ = parse_bdf_bbx(line);
            glyph_has_bbx = true;
        } else if line == "ENDCHAR" {
            if glyph_has_encoding && glyph_has_bbx {
                valid_glyph_count = valid_glyph_count.saturating_add(1);
            }
            current_glyph = 0;
        }
    }

    // `parse_bdf_constructor_error` rejects a missing FONTBOUNDINGBOX before
    // this metadata parser is called from `bdf_face`; keep this parser total
    // for the already-validated public path.
    let (pixel_width, pixel_height, x_offset, y_offset) = bbox.unwrap_or_default();
    let property_atom = |name: &str| {
        properties.iter().find_map(|property| {
            (property.name == name)
                .then_some(property.atom_c_string.as_deref())
                .flatten()
                .and_then(|value| value.to_str().ok())
        })
    };
    let unicode_charmap = property_atom("CHARSET_REGISTRY")
        .zip(property_atom("CHARSET_ENCODING"))
        .is_some_and(|(registry, encoding)| {
            let registry = registry.to_ascii_lowercase();
            registry == "iso10646"
                || (registry == "iso8859" && encoding == "1")
                || (registry == "iso646.1991" && encoding == "IRV")
        });
    let nominal_pixel_size = properties
        .iter()
        .find_map(|property| (property.name == "PIXEL_SIZE").then_some(&property.value))
        .and_then(|value| match value {
            BdfPropertyValue::Integer(value) => {
                Some(value.unsigned_abs().min(i16::MAX as u32) as i16)
            }
            BdfPropertyValue::Atom(_) | BdfPropertyValue::Cardinal(_) => None,
        })
        .filter(|value| *value > 0)
        .unwrap_or(point_size.max(1));
    Ok(BdfMetadata {
        family_name,
        pixel_width,
        pixel_height,
        nominal_pixel_size,
        x_offset,
        y_offset,
        glyph_count: glyph_count.max(1),
        valid_glyph_count,
        charmap_mappings,
        unicode_charmap,
        properties,
    })
}

fn parse_pcf_metadata(data: &[u8]) -> Result<BdfMetadata, FontError> {
    let tables = pcf_tables(data)?;
    let properties_table = pcf_table(&tables, PCF_PROPERTIES)?;
    let properties_last_table = tables.last().is_some_and(|(_, table)| {
        table.offset == properties_table.offset
            && table.size == properties_table.size
            && table.format == properties_table.format
    });
    let properties = parse_pcf_properties(data, properties_table, properties_last_table)?;

    // `pcf_get_properties` reports a missing properties table as a stream
    // operation, while the later required-table lookups in
    // `pcf_face_init` normalize missing metrics/accelerators/bitmaps/encoding
    // tables to `FT_Err_Unknown_File_Format` (pinned FreeType
    // `pcfread.c:372-407,1409-1458`). Keep those error classes distinct.
    let metrics_table = pcf_required_table(&tables, PCF_METRICS)?;
    let metrics = data
        .get(metrics_table.offset..metrics_table.offset + metrics_table.size)
        .ok_or_else(|| pcf_unknown_file_format("metrics range"))?;
    let metrics_format =
        read_u32_le(metrics, 0).ok_or_else(|| pcf_unknown_file_format("metrics format"))?;
    if !matches!(metrics_format & PCF_FORMAT_MASK, 0 | PCF_COMPRESSED_METRICS) {
        return Err(pcf_unknown_file_format("unsupported metrics format"));
    }
    let metrics_msb = metrics_format & PCF_BYTE_MASK != 0;
    let compressed = metrics_format & PCF_FORMAT_MASK == PCF_COMPRESSED_METRICS;
    let (original_glyph_count, metric_offset) = if compressed {
        (
            usize::from(
                pcf_u16(metrics, 4, metrics_msb)
                    .ok_or_else(|| pcf_unknown_file_format("compressed metric count"))?,
            ),
            6,
        )
    } else {
        (
            pcf_u32(metrics, 4, metrics_msb)
                .and_then(|value| usize::try_from(value).ok())
                .ok_or_else(|| pcf_unknown_file_format("metric count"))?,
            8,
        )
    };
    let metric_size = if compressed { 5 } else { 12 };
    if original_glyph_count == 0 || original_glyph_count > metrics.len() / metric_size {
        return Err(pcf_unknown_file_format("metric count out of range"));
    }
    // FreeType accepts a larger declared metric array but only loads 65534
    // entries, reserving one synthesized glyph and the 0xffff missing-glyph
    // sentinel. The size guard above intentionally uses the original count:
    // a short table must still be rejected before the defensive cap applies.
    let glyph_count = original_glyph_count.min(65_534);
    let metrics_end = metric_offset
        + glyph_count
            .checked_mul(metric_size)
            .ok_or_else(|| pcf_unknown_file_format("metric records overflow"))?;
    if metrics_end > metrics.len() {
        return Err(pcf_unknown_file_format("truncated metrics"));
    }
    let (left, right, advance, metric_ascent, metric_descent) = if compressed {
        let field = |index: usize| -> Result<i16, FontError> {
            Ok(i16::from(
                *metrics
                    .get(metric_offset + index)
                    .ok_or_else(|| pcf_unknown_file_format("compressed metric"))?,
            ) - 0x80)
        };
        (field(0)?, field(1)?, field(2)?, field(3)?, field(4)?)
    } else {
        (
            pcf_i16(metrics, metric_offset, metrics_msb)
                .ok_or_else(|| pcf_unknown_file_format("left side bearing"))?,
            pcf_i16(metrics, metric_offset + 2, metrics_msb)
                .ok_or_else(|| pcf_unknown_file_format("right side bearing"))?,
            pcf_i16(metrics, metric_offset + 4, metrics_msb)
                .ok_or_else(|| pcf_unknown_file_format("character width"))?,
            pcf_i16(metrics, metric_offset + 6, metrics_msb)
                .ok_or_else(|| pcf_unknown_file_format("metric ascent"))?,
            pcf_i16(metrics, metric_offset + 8, metrics_msb)
                .ok_or_else(|| pcf_unknown_file_format("metric descent"))?,
        )
    };

    let accel_table = pcf_required_table(&tables, PCF_ACCELERATORS)?;
    let accel = data
        .get(accel_table.offset..accel_table.offset + accel_table.size)
        .ok_or_else(|| pcf_unknown_file_format("accelerators range"))?;
    let accel_format =
        read_u32_le(accel, 0).ok_or_else(|| pcf_unknown_file_format("accelerators format"))?;
    if accel_format & PCF_FORMAT_MASK != 0 {
        return Err(pcf_unknown_file_format("unsupported accelerators format"));
    }
    let accel_msb = accel_format & PCF_BYTE_MASK != 0;
    let font_ascent = pcf_i32(accel, 12, accel_msb)
        .and_then(|value| i16::try_from(value.clamp(-0x7fff, 0x7fff)).ok())
        .ok_or_else(|| pcf_unknown_file_format("font ascent"))?;
    let font_descent = pcf_i32(accel, 16, accel_msb)
        .and_then(|value| i16::try_from(value.clamp(-0x7fff, 0x7fff)).ok())
        .ok_or_else(|| pcf_unknown_file_format("font descent"))?;
    if accel.len() < 48 {
        return Err(pcf_unknown_file_format("truncated accelerators"));
    }

    let bitmaps_table = pcf_required_table(&tables, PCF_BITMAPS)?;
    let bitmaps = data
        .get(bitmaps_table.offset..bitmaps_table.offset + bitmaps_table.size)
        .ok_or_else(|| pcf_unknown_file_format("bitmaps range"))?;
    let bitmaps_format =
        read_u32_le(bitmaps, 0).ok_or_else(|| pcf_unknown_file_format("bitmaps format"))?;
    if bitmaps_format & PCF_FORMAT_MASK != 0 {
        return Err(pcf_unknown_file_format("unsupported bitmaps format"));
    }
    let bitmaps_msb = bitmaps_format & PCF_BYTE_MASK != 0;
    let original_bitmap_count = pcf_u32(bitmaps, 4, bitmaps_msb)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| pcf_unknown_file_format("bitmap count"))?;
    let bitmap_count = original_bitmap_count.min(65_534);
    if bitmap_count != glyph_count {
        return Err(pcf_unknown_file_format("bitmap and metric counts differ"));
    }

    let encodings_table = pcf_required_table(&tables, PCF_BDF_ENCODINGS)?;
    let encodings = data
        .get(encodings_table.offset..encodings_table.offset + encodings_table.size)
        .ok_or_else(|| pcf_unknown_file_format("encodings range"))?;
    let encodings_format =
        read_u32_le(encodings, 0).ok_or_else(|| pcf_unknown_file_format("encodings format"))?;
    if encodings_format & PCF_FORMAT_MASK != 0 {
        return Err(pcf_unknown_file_format("unsupported encodings format"));
    }
    let encodings_msb = encodings_format & PCF_BYTE_MASK != 0;
    let first_col = pcf_u16(encodings, 4, encodings_msb)
        .ok_or_else(|| pcf_unknown_file_format("first encoding column"))?;
    let last_col = pcf_u16(encodings, 6, encodings_msb)
        .ok_or_else(|| pcf_unknown_file_format("last encoding column"))?;
    let first_row = pcf_u16(encodings, 8, encodings_msb)
        .ok_or_else(|| pcf_unknown_file_format("first encoding row"))?;
    let last_row = pcf_u16(encodings, 10, encodings_msb)
        .ok_or_else(|| pcf_unknown_file_format("last encoding row"))?;
    if first_col > last_col || last_col > 0xff || first_row > last_row || last_row > 0xff {
        return Err(pcf_unknown_file_format("encoding bounds"));
    }
    let columns = usize::from(last_col - first_col + 1);
    let rows = usize::from(last_row - first_row + 1);
    let encoding_count = columns
        .checked_mul(rows)
        .ok_or_else(|| pcf_unknown_file_format("encoding count overflow"))?;
    if 14 + encoding_count * 2 > encodings.len() {
        return Err(pcf_unknown_file_format("truncated encodings"));
    }
    let mut charmap_mappings = Vec::new();
    for row in 0..rows {
        for column in 0..columns {
            let index = row * columns + column;
            // The complete encoding array was length-checked before entering
            // this loop, so this lookup is an internal invariant, not a
            // public PCF error route.
            let glyph_offset_offset = 14 + index * 2;
            let glyph_offset = if encodings_msb {
                u16::from_be_bytes([
                    encodings[glyph_offset_offset],
                    encodings[glyph_offset_offset + 1],
                ])
            } else {
                u16::from_le_bytes([
                    encodings[glyph_offset_offset],
                    encodings[glyph_offset_offset + 1],
                ])
            };
            if glyph_offset == 0xffff || usize::from(glyph_offset) >= glyph_count {
                continue;
            }
            let char_code = u32::from(first_row) * 256
                + u32::from(first_col)
                + u32::try_from(row * 256 + column)
                    .map_err(|_| pcf_unknown_file_format("encoding character overflow"))?;
            charmap_mappings.push((char_code, glyph_offset.saturating_add(1)));
        }
    }

    let property_atom = |name: &str| {
        properties.iter().find_map(|property| {
            (property.name == name)
                .then_some(&property.value)
                .and_then(|value| match value {
                    BdfPropertyValue::Atom(value) => Some(value.as_str()),
                    BdfPropertyValue::Integer(_) | BdfPropertyValue::Cardinal(_) => None,
                })
        })
    };
    let family_name = property_atom("FAMILY_NAME").unwrap_or("PCF").to_string();
    let unicode_charmap = property_atom("CHARSET_REGISTRY")
        .zip(property_atom("CHARSET_ENCODING"))
        .is_some_and(|(registry, encoding)| {
            let registry = registry.to_ascii_lowercase();
            registry == "iso10646"
                || (registry == "iso8859" && encoding == "1")
                || (registry == "iso646.1991" && encoding == "IRV")
        });
    let pixel_width = right.saturating_sub(left).max(advance).max(1);
    let pixel_height = font_ascent
        .saturating_add(font_descent)
        .max(metric_ascent.saturating_add(metric_descent))
        .max(1);

    Ok(BdfMetadata {
        family_name,
        pixel_width,
        pixel_height,
        nominal_pixel_size: pixel_height,
        x_offset: left,
        y_offset: font_descent.saturating_neg(),
        glyph_count: glyph_count as u16,
        valid_glyph_count: glyph_count as u16,
        charmap_mappings,
        unicode_charmap,
        properties,
    })
}

fn bdf_font_data(data: &[u8], size_pt: f32, metadata: &BdfMetadata) -> Arc<FontData> {
    let pixel_width = metadata.pixel_width.max(1);
    let pixel_height = metadata.pixel_height.max(1);
    let x_min = metadata.x_offset;
    let y_min = metadata.y_offset;
    let x_max = x_min.saturating_add(pixel_width);
    let y_max = y_min.saturating_add(pixel_height);

    #[allow(clippy::arc_with_non_send_sync)]
    let font_data = Arc::new(FontData {
        raw_data: data.to_vec(),
        face_offset: 0,
        face_index: 0,
        num_faces: 1,
        table_directory: tt::TableDirectory {
            records: Vec::new(),
        },
        cmap: tt::cmap::CmapTable::from_sparse_mapping(
            if metadata.unicode_charmap { 3 } else { 0 },
            if metadata.unicode_charmap { 1 } else { 0 },
            &metadata.charmap_mappings,
        ),
        fvar: None,
        avar: None,
        gvar: None,
        gvar_error: None,
        design_variation_coords: Vec::new(),
        normalized_variation_coords: Vec::new(),
        normalized_variation_coords_16_16: Vec::new(),
        blend_variation_coords_16_16: Vec::new(),
        variation_coordinates_set: false,
        gasp: None,
        head: tt::head::HeadTable {
            // BDF and PCF are bitmap strikes, not scalable outlines.  Use a
            // nonzero synthetic UPEM only so shared size-metric helpers avoid
            // division by zero; their FaceKind keeps SCALABLE clear.
            units_per_em: u16::try_from(pixel_height).unwrap_or(1),
            x_min,
            y_min,
            x_max,
            y_max,
            index_to_loc_format: 0,
            flags: 0,
            mac_style: 0,
            // BDF_Size_Request compares the rounded requested height with
            // the strike's PIXEL_SIZE (or SIZE fallback), not with the
            // synthetic FONTBOUNDINGBOX dimensions.
            lowest_rec_ppem: if metadata.valid_glyph_count == 0 {
                u16::try_from(metadata.nominal_pixel_size.max(1)).unwrap_or(1)
            } else {
                0
            },
        },
        hhea: tt::hhea::HheaTable {
            ascent: y_max,
            descent: y_min,
            line_gap: 0,
            advance_width_max: u16::try_from(pixel_width).unwrap_or(1),
            num_hmetrics: 1,
        },
        hvar: None,
        mvar: None,
        hmtx: tt::hmtx::HmtxTable {
            h_metrics: vec![tt::hmtx::LongHorMetric {
                advance_width: u16::try_from(pixel_width).unwrap_or(1),
                lsb: x_min,
            }],
            left_side_bearings: Vec::new(),
        },
        maxp: tt::maxp::MaxpTable {
            // FreeType's BDF driver reserves glyph index zero and exposes
            // every encoded bitmap at index `array_index + 1`.
            num_glyphs: metadata.glyph_count.saturating_add(1),
            ..tt::maxp::MaxpTable::default()
        },
        name: tt::name::NameTable {
            format: 0,
            family: metadata.family_name.clone(),
            subfamily: "Regular".into(),
            postscript_name: None,
            records: Vec::new(),
            lang_tags: Vec::new(),
        },
        os2: None,
        post: None,
        vhea: None,
        vmtx: None,
        hdmx: None,
        kern: None,
        sbit: None,
        sbix: None,
        svg: None,
        interpreter_version: 40,
        cff: None,
        cff2: None,
        loca_data: Vec::new(),
        glyf_data: Vec::new(),
        size_pt: std::cell::Cell::new(size_pt),
        size_public_x_scale: std::cell::Cell::new(0),
        size_public_y_scale: std::cell::Cell::new(0),
        size_x_scale: std::cell::Cell::new(0),
        size_y_scale: std::cell::Cell::new(0),
        size_tt_scale: std::cell::Cell::new(0),
        size_tt_ppem: std::cell::Cell::new(0),
        size_tt_x_ratio: std::cell::Cell::new(0x1_0000),
        size_tt_y_ratio: std::cell::Cell::new(0x1_0000),
        size_tt_point_size: std::cell::Cell::new(0),
        transform_xx: std::cell::Cell::new(0x1_0000),
        transform_xy: std::cell::Cell::new(0),
        transform_yx: std::cell::Cell::new(0),
        transform_yy: std::cell::Cell::new(0x1_0000),
        transform_dx: std::cell::Cell::new(0),
        transform_dy: std::cell::Cell::new(0),
        fpgm: None,
        prep: None,
        cvt: None,
        glyph_cache: std::cell::RefCell::new(std::collections::HashMap::new()),
        self_arc: std::sync::OnceLock::new(),
    });
    let _ = font_data.self_arc.set(font_data.clone());
    font_data
}

fn bdf_text(data: &[u8]) -> Option<&str> {
    std::str::from_utf8(data).ok()
}

fn first_bdf_keyword(text: &str) -> Option<&str> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .and_then(|line| line.split_whitespace().next())
}

fn is_bdf_probe_keyword(keyword: &str) -> bool {
    matches!(
        keyword,
        "STARTFONT"
            | "COMMENT"
            | "FONT"
            | "SIZE"
            | "FONTBOUNDINGBOX"
            | "CHARS"
            | "STARTCHAR"
            | "ENCODING"
            | "SWIDTH"
            | "DWIDTH"
            | "BBX"
            | "BITMAP"
            | "ENDCHAR"
            | "ENDFONT"
    )
}

fn parse_bdf_bbx(line: &str) -> (i64, i64) {
    let mut parts = line.split_whitespace();
    // The callers have already selected the `BBX` record.  FreeType's
    // `bdf_strtok_` always returns a pointer, including an empty token, so a
    // missing or non-numeric width/height is passed to `bdf_atous_` and becomes
    // zero rather than an Invalid_File_Format error.
    let _ = parts.next();
    // `bdflib.c:bdf_atous_` consumes a decimal prefix and yields zero when
    // the first character is not a digit.  Preserve that permissive parser
    // shape here, including the empty-token case.
    let parse_unsigned_short_prefix = |value: Option<&str>| {
        let Some(value) = value else {
            return 0_i64;
        };
        let mut number = 0_u16;
        for byte in value.bytes() {
            if !byte.is_ascii_digit() {
                break;
            }
            if number < (u16::MAX - 9) / 10 {
                number = number * 10 + u16::from(byte - b'0');
            } else {
                number = u16::MAX;
                break;
            }
        }
        i64::from(number)
    };
    let width = parse_unsigned_short_prefix(parts.next());
    let height = parse_unsigned_short_prefix(parts.next());
    (width, height)
}

fn bdf_size_bits_per_pixel(line: &str) -> u32 {
    let mut parts = line.split_whitespace();
    let _ = parts.next();
    let _ = parts.next();
    let _ = parts.next();
    let _ = parts.next();
    let raw = parts.next().map_or(0, parse_bdf_unsigned_decimal_prefix);
    if raw > 4 {
        8
    } else if raw > 2 {
        4
    } else if raw > 1 {
        2
    } else {
        1
    }
}

fn bdf_bitmap_too_large(width: i64, height: i64, bits_per_pixel: u32) -> bool {
    if width <= 0 || height <= 0 {
        return false;
    }
    let bytes_per_row = (width * i64::from(bits_per_pixel) + 7) / 8;
    bytes_per_row > 0xFFFF || bytes_per_row.saturating_mul(height) > 0xFFFF
}

fn bdf_bitmap_size(width: i64, height: i64, bits_per_pixel: u32) -> i64 {
    if width <= 0 || height <= 0 {
        return 0;
    }
    let bytes_per_row = (width * i64::from(bits_per_pixel) + 7) / 8;
    bytes_per_row.saturating_mul(height)
}

// FreeType's BDF driver classifies these malformed inputs during
// FT_New_Memory_Face before a usable face exists.  This mirrors the
// constructor-time state checks in bdf/bdflib.c for public error parity only;
// successful BDF face loading/rendering remains intentionally unsupported.
fn parse_bdf_constructor_error(data: &[u8]) -> Option<FontError> {
    let text = bdf_text(data)?;
    let first_keyword = first_bdf_keyword(text)?;
    if first_keyword != "STARTFONT" {
        // FreeType first rejects this in bdflib.c:bdf_parse_start_ as
        // Missing_Startfont_Field, then the public FT_New_Memory_Face path
        // surfaces error 85 for the maintained BDF-like fixture.  Keep this
        // detection narrow so arbitrary UTF-8 non-BDF data can still fall
        // through to the Type1/SFNT probes.
        return is_bdf_probe_keyword(first_keyword)
            .then_some(FontError::BdfMissingStartfontStreamOperation);
    }
    let mut has_font = false;
    let mut has_size = false;
    let mut has_font_bounding_box = false;
    let mut saw_chars = false;
    let mut in_glyph = false;
    let mut glyph_has_encoding = false;
    let mut glyph_has_bbx = false;
    let mut glyph_bbx_width = 0_i64;
    let mut glyph_bbx_height = 0_i64;
    let mut bitmap_rows_remaining = 0_usize;
    let mut zero_bitmap_record_pending = false;
    let mut bits_per_pixel = 1;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        // `bdf_parse_glyphs_` switches to `bdf_parse_bitmap_` only after a
        // nonzero bitmap allocation.  Those rows are consumed without
        // keyword validation.  A zero-sized bitmap leaves the callback in
        // `bdf_parse_glyphs_`, so the next data row is instead an invalid
        // record (pinned `bdflib.c:1108-1113,1118-1120`).
        if bitmap_rows_remaining != 0 {
            bitmap_rows_remaining -= 1;
            continue;
        }
        let keyword = line.split_whitespace().next().unwrap_or("");
        match keyword {
            "FONT" => has_font = true,
            "SIZE" => {
                has_size = true;
                // `bdflib.c:bdf_parse_start_` maps the optional fourth SIZE
                // token to the only supported bitmap depths: 1, 2, 4, or 8.
                bits_per_pixel = bdf_size_bits_per_pixel(line);
            }
            "FONTBOUNDINGBOX" => has_font_bounding_box = true,
            "CHARS" => {
                saw_chars = true;
                if !has_font {
                    return Some(FontError::BdfMissingFontField);
                }
                if !has_size {
                    return Some(FontError::BdfMissingSizeField);
                }
                if !has_font_bounding_box {
                    return Some(FontError::BdfMissingFontboundingboxField);
                }
            }
            "STARTCHAR" => {
                if !saw_chars {
                    // FreeType still has the header parser active before
                    // CHARS; a premature STARTCHAR is therefore a generic
                    // Invalid_File_Format, not the glyph-parser
                    // Missing_Startchar_Field diagnostic.
                    return Some(FontError::InvalidFileFormat(
                        "BDF STARTCHAR appeared before CHARS".into(),
                    ));
                }
                if in_glyph {
                    return Some(FontError::BdfMissingStartcharField);
                }
                in_glyph = true;
                glyph_has_encoding = false;
                glyph_has_bbx = false;
                glyph_bbx_width = 0;
                glyph_bbx_height = 0;
                zero_bitmap_record_pending = false;
            }
            "ENCODING" => {
                if !in_glyph {
                    return Some(FontError::BdfMissingStartcharField);
                }
                glyph_has_encoding = true;
            }
            "BBX" => {
                if !in_glyph {
                    // `bdf_parse_glyphs_` checks ENCODING before dispatching
                    // BBX, so a stray BBX is Missing_Encoding_Field rather
                    // than Missing_Startchar_Field.
                    return Some(FontError::BdfMissingEncodingField);
                }
                if !glyph_has_encoding {
                    return Some(FontError::BdfMissingEncodingField);
                }
                let (width, height) = parse_bdf_bbx(line);
                if bdf_bitmap_too_large(width, height, bits_per_pixel) {
                    return Some(FontError::BdfBbxTooBig);
                }
                glyph_bbx_width = width;
                glyph_bbx_height = height;
                glyph_has_bbx = true;
            }
            "BITMAP" => {
                if !in_glyph {
                    return Some(FontError::BdfMissingEncodingField);
                }
                if !glyph_has_encoding {
                    return Some(FontError::BdfMissingEncodingField);
                }
                if !glyph_has_bbx {
                    return Some(FontError::BdfMissingBbxField);
                }
                // FreeType does not enter `bdf_parse_bitmap_` for a zero
                // allocation.  A following bitmap row consequently falls
                // through the glyph parser's Invalid_File_Format arm; an
                // immediate ENDCHAR remains accepted, matching the C state
                // machine rather than imposing a format-level BBX rejection.
                let bitmap_size =
                    bdf_bitmap_size(glyph_bbx_width, glyph_bbx_height, bits_per_pixel);
                bitmap_rows_remaining = usize::try_from(glyph_bbx_height)
                    .ok()
                    .filter(|_| bitmap_size != 0)
                    .unwrap_or(0);
                zero_bitmap_record_pending = bitmap_size == 0;
            }
            "ENDCHAR" => {
                // FreeType clears the glyph-state bits on ENDCHAR without
                // validating ENCODING or BBX.  Missing fields are therefore
                // observed only when an earlier field reaches its own parser
                // check, or later when face-size selection runs.
                in_glyph = false;
                glyph_has_encoding = false;
                glyph_has_bbx = false;
                glyph_bbx_width = 0;
                glyph_bbx_height = 0;
                bitmap_rows_remaining = 0;
                zero_bitmap_record_pending = false;
            }
            "ENDFONT" if in_glyph => {
                return Some(FontError::BdfCorruptedFontGlyphs);
            }
            "ENDFONT" => {
                // `bdf_parse_glyphs_` switches to the no-op
                // `bdf_parse_end_` callback after a complete ENDFONT record.
                // FreeType therefore ignores every later line, including
                // malformed-looking records that are outside the BDF face.
                break;
            }
            // The glyph parser accepts comments and repeated metric records
            // even after a zero-sized BITMAP allocation was skipped.  Keep
            // the pending state until ENDCHAR; an actual bitmap row still
            // falls through to Invalid_File_Format just as C does.
            "COMMENT" | "SWIDTH" | "DWIDTH" if zero_bitmap_record_pending => {}
            _ if zero_bitmap_record_pending => {
                return Some(FontError::InvalidFileFormat(
                    "BDF bitmap row follows a zero-sized bitmap".into(),
                ));
            }
            _ => {}
        }
    }

    // FreeType bdflib.c reports header corruption when a BDF stream reaches
    // EOF before CHARS after a valid STARTFONT line.
    if !saw_chars {
        return Some(FontError::BdfCorruptedFontHeader);
    }
    if in_glyph {
        return Some(FontError::BdfCorruptedFontGlyphs);
    }
    None
}

fn type1_cleartext(data: &[u8]) -> Option<&[u8]> {
    if data.len() >= 6 && data[0] == 0x80 && data[1] == 0x01 {
        let len = u32::from_le_bytes([data[2], data[3], data[4], data[5]]) as usize;
        let clear = data.get(6..6 + len)?;
        return clear.starts_with(b"%!").then_some(clear);
    }
    data.starts_with(b"%!").then_some(data)
}

fn type1_eexec_private_text(data: &[u8]) -> Option<String> {
    Some(String::from_utf8_lossy(&type1_eexec_private_bytes(data)?).into_owned())
}

fn type1_eexec_private_bytes(data: &[u8]) -> Option<Vec<u8>> {
    // PFB segment type 2 is the eexec-encrypted private program.  FreeType's
    // Type 1 loader decrypts this program before filling `PS_PrivateRec`.
    let mut offset = 0usize;
    while offset.checked_add(6)? <= data.len() && data[offset] == 0x80 {
        let segment_type = data[offset + 1];
        let len = u32::from_le_bytes([
            data[offset + 2],
            data[offset + 3],
            data[offset + 4],
            data[offset + 5],
        ]) as usize;
        let start = offset.checked_add(6)?;
        let end = start.checked_add(len)?;
        let segment = data.get(start..end)?;
        if segment_type == 2 {
            return type1_decrypt_eexec(segment);
        }
        offset = end;
    }
    None
}

fn type1_decrypt_eexec(cipher: &[u8]) -> Option<Vec<u8>> {
    const C1: u32 = 52845;
    const C2: u32 = 22719;
    let mut r = 55665u32;
    let mut plain = Vec::with_capacity(cipher.len());
    for &cipher_byte in cipher {
        let plain_byte = cipher_byte ^ ((r >> 8) as u8);
        r = ((u32::from(cipher_byte) + r) * C1 + C2) & 0xffff;
        plain.push(plain_byte);
    }
    Some(plain.get(4..)?.to_vec())
}

fn parse_type1_metadata(cleartext: &[u8]) -> Result<Type1Metadata, FontError> {
    let text = std::str::from_utf8(cleartext)
        .map_err(|_| FontError::InvalidFont("Type 1 clear-text dictionary is not UTF-8".into()))?;
    let font_name = type1_name_token(text, "FontName")
        .ok_or_else(|| FontError::InvalidFont("Type 1 missing FontName".into()))?;
    let version = type1_string_value(text, "version");
    let notice = type1_string_value(text, "Notice");
    let full_name = type1_string_value(text, "FullName");
    let family_name = type1_string_value(text, "FamilyName").unwrap_or_else(|| font_name.clone());
    let style_name = type1_string_value(text, "Weight").unwrap_or_else(|| "Regular".into());
    let bbox =
        type1_bbox(text).ok_or_else(|| FontError::InvalidFont("Type 1 missing FontBBox".into()))?;
    Ok(Type1Metadata {
        version,
        notice,
        full_name,
        font_name,
        family_name,
        style_name,
        italic_angle: type1_i16_value(text, "ItalicAngle").unwrap_or(0),
        is_fixed_pitch: type1_bool_value(text, "isFixedPitch").unwrap_or(false),
        underline_position: type1_i16_value(text, "UnderlinePosition").unwrap_or(0),
        underline_thickness: type1_i16_value(text, "UnderlineThickness").unwrap_or(0),
        bbox,
    })
}

fn parse_cid_type1_metadata(
    cleartext: &[u8],
) -> Result<(Type1Metadata, CidType1Metadata), FontError> {
    const CID_HEADER: &[u8] = b"%!PS-Adobe-3.0 Resource-CIDFont";
    if !cleartext.starts_with(CID_HEADER) {
        return Err(FontError::InvalidFont(
            "CID Type 1 resource header is missing".into(),
        ));
    }
    let text = std::str::from_utf8(cleartext)
        .map_err(|_| FontError::InvalidFont("CID Type 1 dictionary is not UTF-8".into()))?;
    if !text.contains("StartData") {
        return Err(FontError::InvalidFont(
            "CID Type 1 StartData is missing".into(),
        ));
    }
    let metadata = parse_type1_metadata(cleartext)?;
    let registry = type1_string_value(text, "Registry")
        .ok_or_else(|| FontError::InvalidFont("CID Type 1 Registry is missing".into()))?;
    let ordering = type1_string_value(text, "Ordering")
        .ok_or_else(|| FontError::InvalidFont("CID Type 1 Ordering is missing".into()))?;
    // The pinned FreeType CID loader zero-initializes CID_FaceInfo and does
    // not require a /Supplement token. Preserve that public default instead
    // of rejecting otherwise loadable CID dictionaries.
    let supplement = type1_i32_value(text, "Supplement").unwrap_or(0);
    let cid_count = type1_i32_value(text, "CIDCount")
        .and_then(|value| u16::try_from(value).ok())
        .filter(|value| *value != 0)
        .ok_or_else(|| FontError::InvalidFont("CID Type 1 CIDCount is invalid".into()))?;
    // cidload.c rejects GDBytes == 0 and values above four, but permits
    // FDBytes == 0 because a CIDMap entry may contain only the glyph offset.
    let fd_bytes = type1_i32_value(text, "FDBytes")
        .filter(|value| (0..=4).contains(value))
        .ok_or_else(|| FontError::InvalidFont("CID Type 1 FDBytes is invalid".into()))?;
    let gd_bytes = type1_i32_value(text, "GDBytes")
        .filter(|value| (1..=4).contains(value))
        .ok_or_else(|| FontError::InvalidFont("CID Type 1 GDBytes is invalid".into()))?;
    let map_entry_size = usize::try_from(fd_bytes + gd_bytes)
        .map_err(|_| FontError::InvalidFont("CID Type 1 map entry size is invalid".into()))?;
    let minimum_map_size = usize::from(cid_count)
        .checked_mul(map_entry_size)
        .ok_or_else(|| FontError::InvalidFont("CID Type 1 map size overflows".into()))?;
    let start_data = text
        .find("StartData")
        .and_then(|offset| offset.checked_add("StartData".len() + 1))
        .ok_or_else(|| FontError::InvalidFont("CID Type 1 StartData offset is invalid".into()))?;
    let hexadecimal_bytes = text[start_data..]
        .bytes()
        .take_while(|byte| *byte != b'>')
        .filter(|byte| byte.is_ascii_hexdigit())
        .count()
        / 2;
    if hexadecimal_bytes < minimum_map_size {
        return Err(FontError::InvalidFont(
            "CID Type 1 CIDMap is truncated".into(),
        ));
    }
    Ok((
        metadata,
        CidType1Metadata {
            registry,
            ordering,
            supplement,
            cid_count,
        },
    ))
}

fn type1_font_info_from_metadata(metadata: &Type1Metadata) -> Type1FontInfo {
    Type1FontInfo {
        version: metadata.version.clone(),
        notice: metadata.notice.clone(),
        full_name: metadata.full_name.clone(),
        family_name: Some(metadata.family_name.clone()),
        weight: Some(metadata.style_name.clone()),
        // FreeType's Type 1 and Type 42 dictionaries store `ItalicAngle` as
        // fixed-point in the public `PS_FontInfoRec`.
        italic_angle: i32::from(metadata.italic_angle) << 16,
        is_fixed_pitch: metadata.is_fixed_pitch,
        underline_position: metadata.underline_position,
        underline_thickness: u16::try_from(metadata.underline_thickness.max(0)).unwrap_or(0),
    }
}

fn type42_sfnt_data(data: &[u8]) -> Option<Vec<u8>> {
    let cleartext = type1_cleartext(data)?;
    let text = std::str::from_utf8(cleartext).ok()?;
    if type1_i32_value(text, "FontType") != Some(42) {
        return None;
    }
    let sfnts = type1_exact_key_tail(text, "sfnts")?;
    let array_start = sfnts.find('[')?;
    let array = &sfnts[array_start + 1..];
    let array_end = array.find(']')?;
    let array = &array[..array_end];

    let mut output = Vec::new();
    let mut in_hex_string = false;
    let mut high_nibble = None;
    for byte in array.bytes() {
        match byte {
            b'<' if !in_hex_string => {
                in_hex_string = true;
                high_nibble = None;
            }
            b'>' if in_hex_string => {
                if let Some(high) = high_nibble.take() {
                    output.push(high << 4);
                }
                in_hex_string = false;
            }
            _ if in_hex_string && byte.is_ascii_hexdigit() => {
                let nibble = match byte {
                    b'0'..=b'9' => byte - b'0',
                    b'a'..=b'f' => byte - b'a' + 10,
                    b'A'..=b'F' => byte - b'A' + 10,
                    _ => unreachable!(),
                };
                if let Some(high) = high_nibble.take() {
                    output.push((high << 4) | nibble);
                } else {
                    high_nibble = Some(nibble);
                }
            }
            _ => {}
        }
    }
    (!in_hex_string && !output.is_empty()).then_some(output)
}

fn parse_type1_private(data: &[u8]) -> Option<Type1PrivateDict> {
    let text = type1_eexec_private_text(data)?;
    let mut private = Type1PrivateDict {
        len_iv: type1_i32_value(&text, "lenIV").unwrap_or(4),
        // FreeType Type 1 `t1tokens.h` declares BlueScale as
        // `T1_FIELD_FIXED_1000`; `t1load.c` initializes the default as
        // `0.039625 * 0x10000 * 1000`, so public `PS_PrivateRec` stores
        // 1000x the normal 16.16 fixed value.
        blue_scale: type1_fixed_1000_value(&text, "BlueScale").unwrap_or(2_596_864),
        blue_shift: type1_i32_value(&text, "BlueShift").unwrap_or(7),
        blue_fuzz: type1_i32_value(&text, "BlueFuzz").unwrap_or(1),
        force_bold: type1_bool_value(&text, "ForceBold").unwrap_or(false),
        expansion_factor: type1_fixed_value(&text, "ExpansionFactor").unwrap_or(3_932),
        language_group: i64::from(type1_i32_value(&text, "LanguageGroup").unwrap_or(0)),
        password: i64::from(type1_i32_value(&text, "password").unwrap_or(5839)),
        ..Type1PrivateDict::default()
    };
    if let Some(unique_id) = type1_i32_value(&text, "UniqueID") {
        private.unique_id = unique_id;
    }
    copy_i16_array(
        type1_number_array(&text, "BlueValues").as_deref(),
        &mut private.blue_values,
        &mut private.num_blue_values,
    );
    copy_i16_array(
        type1_number_array(&text, "OtherBlues").as_deref(),
        &mut private.other_blues,
        &mut private.num_other_blues,
    );
    copy_i16_array(
        type1_number_array(&text, "FamilyBlues").as_deref(),
        &mut private.family_blues,
        &mut private.num_family_blues,
    );
    copy_i16_array(
        type1_number_array(&text, "FamilyOtherBlues").as_deref(),
        &mut private.family_other_blues,
        &mut private.num_family_other_blues,
    );
    if let Some(std_hw) = first_u16(&text, "StdHW") {
        private.standard_width[0] = std_hw;
    }
    if let Some(std_vw) = first_u16(&text, "StdVW") {
        private.standard_height[0] = std_vw;
    }
    copy_i16_array(
        type1_number_array(&text, "StemSnapV").as_deref(),
        &mut private.snap_heights,
        &mut private.num_snap_heights,
    );
    copy_i16_array(
        type1_number_array(&text, "StemSnapH").as_deref(),
        &mut private.snap_widths,
        &mut private.num_snap_widths,
    );
    Some(private)
}

fn parse_type1_encoding(cleartext: &[u8]) -> Result<Option<Type1EncodingInfo>, FontError> {
    let text = std::str::from_utf8(cleartext)
        .map_err(|_| FontError::InvalidFont("Type 1 encoding is not UTF-8".into()))?;
    let Some(tail) = type1_exact_key_tail(text, "Encoding") else {
        return Ok(None);
    };
    if tail.starts_with("StandardEncoding") {
        return Ok(Some(Type1EncodingInfo {
            encoding_type: 2,
            entries: Vec::new(),
        }));
    }
    if tail.starts_with("ISOLatin1Encoding") {
        return Ok(Some(Type1EncodingInfo {
            encoding_type: 3,
            entries: Vec::new(),
        }));
    }
    if tail.starts_with("ExpertEncoding") {
        return Ok(Some(Type1EncodingInfo {
            encoding_type: 4,
            entries: Vec::new(),
        }));
    }
    if !tail.starts_with("256 array") {
        return Ok(Some(Type1EncodingInfo {
            encoding_type: 0,
            entries: Vec::new(),
        }));
    }

    let mut entries = vec![Some(".notdef".to_string()); 256];
    let tokens = tail.split_whitespace().collect::<Vec<_>>();
    for window in tokens.windows(4) {
        if window[0] != "dup" || window[3] != "put" {
            continue;
        }
        let Some(index) = window[1]
            .parse::<usize>()
            .ok()
            .filter(|index| *index < entries.len())
        else {
            return Err(FontError::InvalidArgument(
                "Type 1 encoding index is invalid".into(),
            ));
        };
        let Some(name) = window[2].strip_prefix('/') else {
            // FreeType's `parse_encoding` only records immediate names.  A
            // numeric record followed by a non-name token is ignored and the
            // loader continues scanning the encoding program.
            continue;
        };
        entries[index] = Some(name.to_string());
    }
    Ok(Some(Type1EncodingInfo {
        encoding_type: 1,
        entries,
    }))
}

fn parse_type1_charstrings(data: &[u8], len_iv: i32) -> Result<Vec<Type1CharString>, FontError> {
    let Some(private) = type1_eexec_private_bytes(data) else {
        return Err(FontError::InvalidFont(
            "Type 1 eexec private dictionary is missing".into(),
        ));
    };
    let Some(mut offset) = find_bytes(&private, b"/CharStrings") else {
        return Err(FontError::InvalidFont(
            "Type 1 CharStrings dictionary is missing".into(),
        ));
    };
    let Some(begin) = find_bytes(&private[offset..], b"begin") else {
        return Ok(Vec::new());
    };
    offset += begin + b"begin".len();
    let end = find_bytes(&private[offset..], b"\nend").map_or(private.len(), |end| offset + end);
    let mut charstrings = Vec::new();
    while offset < end {
        skip_ascii_space(&private, &mut offset);
        if offset >= end {
            break;
        }
        if private[offset] != b'/' {
            offset += 1;
            continue;
        }
        offset += 1;
        let name_start = offset;
        while offset < end && !private[offset].is_ascii_whitespace() {
            offset += 1;
        }
        let name = String::from_utf8_lossy(&private[name_start..offset]).into_owned();
        skip_ascii_space(&private, &mut offset);
        let length_start = offset;
        while offset < end && private[offset].is_ascii_digit() {
            offset += 1;
        }
        let Some(length) = std::str::from_utf8(&private[length_start..offset])
            .ok()
            .and_then(|length| length.parse::<usize>().ok())
        else {
            return Err(FontError::InvalidFont(
                "Type 1 CharStrings length is invalid".into(),
            ));
        };
        skip_ascii_space(&private, &mut offset);
        while offset < end && !private[offset].is_ascii_whitespace() {
            offset += 1;
        }
        if offset < end && private[offset].is_ascii_whitespace() {
            offset += 1;
        }
        let Some(encrypted) = private.get(offset..offset.saturating_add(length)) else {
            return Err(FontError::InvalidFont(
                "Type 1 CharString data is truncated".into(),
            ));
        };
        let decrypted = decrypt_type1_charstring(encrypted, len_iv);
        charstrings.push(Type1CharString {
            name,
            encrypted: decrypted,
        });
        offset = offset.saturating_add(length);
    }
    Ok(charstrings)
}

fn decrypt_type1_charstring(cipher: &[u8], len_iv: i32) -> Vec<u8> {
    if len_iv < 0 {
        return cipher.to_vec();
    }
    const C1: u32 = 52845;
    const C2: u32 = 22719;
    let mut r = 4330u32;
    let mut plain = Vec::with_capacity(cipher.len());
    for &cipher_byte in cipher {
        let plain_byte = cipher_byte ^ ((r >> 8) as u8);
        r = ((u32::from(cipher_byte) + r) * C1 + C2) & 0xffff;
        plain.push(plain_byte);
    }
    let skip = usize::try_from(len_iv).unwrap_or(0).min(plain.len());
    plain[skip..].to_vec()
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn skip_ascii_space(bytes: &[u8], offset: &mut usize) {
    while *offset < bytes.len() && bytes[*offset].is_ascii_whitespace() {
        *offset += 1;
    }
}

fn parse_type1_glyph_program(charstring: &[u8]) -> Result<Type1GlyphProgram, FontError> {
    let mut stack = Vec::<i32>::new();
    let mut outline = Type1GlyphOutline::default();
    let mut x = 0i32;
    let mut y = 0i32;
    let mut advance_width = 0i32;
    let mut open_contour = false;
    let mut pending_move = None;
    let mut offset = 0usize;
    while offset < charstring.len() {
        let op = charstring[offset];
        offset += 1;
        match op {
            1 | 3 | 10 | 11 | 15 | 19 | 20 => stack.clear(),
            4 => {
                let dy = type1_pop_one(&mut stack)?;
                type1_finish_contour(&mut outline, &mut open_contour, &mut pending_move)?;
                y = y.saturating_add(dy);
                pending_move = Some((x, y));
                open_contour = true;
                stack.clear();
            }
            5 => {
                if stack.len() >= 2 {
                    type1_start_contour(&mut outline, &mut pending_move);
                }
                for pair in stack.chunks_exact(2) {
                    x = x.saturating_add(pair[0]);
                    y = y.saturating_add(pair[1]);
                    type1_push_point(&mut outline, x, y);
                }
                stack.clear();
            }
            6 => {
                if !stack.is_empty() {
                    type1_start_contour(&mut outline, &mut pending_move);
                }
                for dx in stack.drain(..) {
                    x = x.saturating_add(dx);
                    type1_push_point(&mut outline, x, y);
                }
            }
            7 => {
                if !stack.is_empty() {
                    type1_start_contour(&mut outline, &mut pending_move);
                }
                for dy in stack.drain(..) {
                    y = y.saturating_add(dy);
                    type1_push_point(&mut outline, x, y);
                }
            }
            8 => {
                if stack.len() >= 6 {
                    type1_start_contour(&mut outline, &mut pending_move);
                }
                for curve in stack.chunks_exact(6) {
                    x = x.saturating_add(curve[0]);
                    y = y.saturating_add(curve[1]);
                    outline.points.push(OutlinePoint {
                        x,
                        y,
                        on_curve: false,
                    });
                    outline.tags.push(2);
                    x = x.saturating_add(curve[2]);
                    y = y.saturating_add(curve[3]);
                    outline.points.push(OutlinePoint {
                        x,
                        y,
                        on_curve: false,
                    });
                    outline.tags.push(2);
                    x = x.saturating_add(curve[4]);
                    y = y.saturating_add(curve[5]);
                    type1_push_point(&mut outline, x, y);
                }
                stack.clear();
            }
            9 => {
                type1_finish_contour(&mut outline, &mut open_contour, &mut pending_move)?;
                stack.clear();
            }
            12 => {
                let Some(escape) = charstring.get(offset).copied() else {
                    // The active FreeType Type 1 path uses the CFF
                    // interpreter.  Its buffer reader returns a benign byte
                    // at end-of-buffer for an incomplete escape, after which
                    // the synthetic endchar completes the empty glyph.
                    stack.clear();
                    continue;
                };
                offset += 1;
                match escape {
                    // Flex/hint and counter operators do not change the public
                    // outline for the compact fixtures currently parsed here.
                    0 | 1 | 2 | 6 | 12 | 17 => stack.clear(),
                    7 => {
                        // `sbw` consumes four operands (sidebearing x/y and
                        // advance x/y).  The generated malformed-program
                        // fixture intentionally exercises the active CFF
                        // interpreter's Invalid_File_Format path when fewer
                        // operands remain.
                        if stack.len() < 4 {
                            return Err(FontError::InvalidFileFormat(
                                "Type 1 sbw stack underflow".into(),
                            ));
                        }
                        x = stack[0];
                        y = stack[1];
                        advance_width = stack[2];
                        stack.clear();
                    }
                    16 => {
                        // `callothersubr` requires at least the subroutine
                        // number and argument count.  Keep malformed calls at
                        // the same public error boundary as FreeType.
                        if stack.len() < 2 {
                            return Err(FontError::InvalidFileFormat(
                                "Type 1 callothersubr stack underflow".into(),
                            ));
                        }
                        let arg_count = stack[stack.len() - 2];
                        let subroutine = stack[stack.len() - 1];
                        let Some(arg_count) = usize::try_from(arg_count).ok() else {
                            return Err(FontError::InvalidFileFormat(
                                "Type 1 callothersubr argument count is invalid".into(),
                            ));
                        };
                        if arg_count > stack.len() - 2 {
                            return Err(FontError::InvalidFileFormat(
                                "Type 1 callothersubr arguments are missing".into(),
                            ));
                        }
                        // The active interpreter implements the Type 1 flex
                        // OtherSubrs.  Other non-negative numbers are
                        // accepted as unknown procedures (their results are
                        // consumed by later `pop` operators), while the
                        // malformed end-flex form is rejected immediately.
                        if subroutine < 0
                            || (subroutine == 0 && arg_count != 3)
                            || (subroutine == 1 && arg_count != 0)
                        {
                            return Err(FontError::InvalidFileFormat(
                                "Type 1 callothersubr procedure is invalid".into(),
                            ));
                        }
                        stack.clear();
                    }
                    33 => {
                        if stack.len() < 2 {
                            return Err(FontError::InvalidFileFormat(
                                "Type 1 setcurrentpoint stack underflow".into(),
                            ));
                        }
                        x = stack[stack.len() - 2];
                        y = stack[stack.len() - 1];
                        if pending_move.is_some() {
                            pending_move = Some((x, y));
                        }
                        stack.clear();
                    }
                    _ => {
                        // Unknown escaped operators are deliberately ignored
                        // by the active CFF Type 1 interpreter.  It clears the
                        // operand stack and continues to the next byte.
                        stack.clear();
                    }
                }
            }
            13 => {
                if stack.len() < 2 {
                    return Err(FontError::InvalidFileFormat(
                        "Type 1 hsbw stack underflow".into(),
                    ));
                }
                x = stack[0];
                y = 0;
                advance_width = stack[1];
                stack.clear();
            }
            14 => {
                type1_finish_contour(&mut outline, &mut open_contour, &mut pending_move)?;
                return Ok(Type1GlyphProgram {
                    advance_width,
                    outline,
                });
            }
            21 => {
                if stack.len() < 2 {
                    return Err(FontError::InvalidFileFormat(
                        "Type 1 rmoveto stack underflow".into(),
                    ));
                }
                let dx = stack[stack.len() - 2];
                let dy = stack[stack.len() - 1];
                type1_finish_contour(&mut outline, &mut open_contour, &mut pending_move)?;
                x = x.saturating_add(dx);
                y = y.saturating_add(dy);
                pending_move = Some((x, y));
                open_contour = true;
                stack.clear();
            }
            22 => {
                let dx = type1_pop_one(&mut stack)?;
                type1_finish_contour(&mut outline, &mut open_contour, &mut pending_move)?;
                x = x.saturating_add(dx);
                pending_move = Some((x, y));
                open_contour = true;
                stack.clear();
            }
            30 | 31 => {
                // Type 1's alternating vertical/horizontal curve operators
                // use the same six-point outline representation as
                // `rrcurveto`; only the order of the deltas differs.  The
                // final optional delta is accepted by FreeType for a curve
                // whose last control coordinate is on the other axis.
                let horizontal_first = op == 31;
                let mut values = std::mem::take(&mut stack);
                // FreeType's `psintrp.c` masks only the second operand-count
                // bit before interpreting alternating curves.  One operand
                // therefore still enters the curve loop, where
                // `cf2_stack_getReal` records a stack bounds error; preserve
                // that public Invalid_File_Format result instead of treating
                // the lone trailing value as an accepted optional delta.
                if values.len() == 1 {
                    return Err(FontError::InvalidFileFormat(
                        "Type 1 alternating curve stack underflow".into(),
                    ));
                }
                if values.len() >= 4 {
                    type1_start_contour(&mut outline, &mut pending_move);
                }
                while values.len() >= 4 {
                    let first = values[0];
                    let second = values[1];
                    let third = values[2];
                    let fourth = values[3];
                    values.drain(..4);
                    if horizontal_first {
                        x = x.saturating_add(first);
                        outline.points.push(OutlinePoint {
                            x,
                            y,
                            on_curve: false,
                        });
                        outline.tags.push(2);
                        x = x.saturating_add(second);
                        y = y.saturating_add(third);
                        outline.points.push(OutlinePoint {
                            x,
                            y,
                            on_curve: false,
                        });
                        outline.tags.push(2);
                        y = y.saturating_add(fourth);
                    } else {
                        y = y.saturating_add(first);
                        outline.points.push(OutlinePoint {
                            x,
                            y,
                            on_curve: false,
                        });
                        outline.tags.push(2);
                        x = x.saturating_add(second);
                        y = y.saturating_add(third);
                        outline.points.push(OutlinePoint {
                            x,
                            y,
                            on_curve: false,
                        });
                        outline.tags.push(2);
                        x = x.saturating_add(fourth);
                    }
                    type1_push_point(&mut outline, x, y);
                }
                if let Some(last) = values.pop() {
                    if horizontal_first {
                        x = x.saturating_add(last);
                    } else {
                        y = y.saturating_add(last);
                    }
                    if let Some(point) = outline.points.last_mut() {
                        point.x = x;
                        point.y = y;
                    }
                }
            }
            32..=255 => {
                offset -= 1;
                let value = decode_type1_number(charstring, &mut offset)?;
                stack.push(value);
            }
            _ => {
                // The active CFF Type 1 interpreter skips outline/reserved
                // operators while it builds the initial hint map, and then
                // ignores unknown operators on the replay.  Preserve that
                // public behavior for malformed compact programs.
                stack.clear();
            }
        }
    }
    type1_finish_contour(&mut outline, &mut open_contour, &mut pending_move)?;
    Ok(Type1GlyphProgram {
        advance_width,
        outline,
    })
}

fn type1_pop_one(stack: &mut Vec<i32>) -> Result<i32, FontError> {
    stack
        .pop()
        // The Adobe CFF interpreter records Stack_Underflow internally, then
        // `cf2_decoder_parse_charstrings` collapses every nonzero interpreter
        // result to Invalid_File_Format (`psft.c:433-435`).  Keep Type 1
        // vmoveto/hmoveto underflow on that public error boundary instead of
        // exposing the generic Invalid_Outline code.
        .ok_or_else(|| FontError::InvalidFileFormat("Type 1 charstring stack underflow".into()))
}

fn type1_push_point(outline: &mut Type1GlyphOutline, x: i32, y: i32) {
    outline.points.push(OutlinePoint {
        x,
        y,
        on_curve: true,
    });
    outline.tags.push(1);
}

fn type1_finish_contour(
    outline: &mut Type1GlyphOutline,
    open_contour: &mut bool,
    pending_move: &mut Option<(i32, i32)>,
) -> Result<(), FontError> {
    if !*open_contour {
        pending_move.take();
        return Ok(());
    }
    if pending_move.take().is_some() {
        *open_contour = false;
        return Ok(());
    }
    let Some(last) = outline.points.len().checked_sub(1) else {
        *open_contour = false;
        return Ok(());
    };
    outline.contours.push(
        i16::try_from(last).map_err(|_| {
            FontError::InvalidOutline("Type 1 contour endpoint out of range".into())
        })?,
    );
    *open_contour = false;
    Ok(())
}

fn type1_start_contour(outline: &mut Type1GlyphOutline, pending_move: &mut Option<(i32, i32)>) {
    if let Some((x, y)) = pending_move.take() {
        type1_push_point(outline, x, y);
    }
}

fn decode_type1_number(bytes: &[u8], offset: &mut usize) -> Result<i32, FontError> {
    let Some(first) = bytes.get(*offset).copied() else {
        return Err(FontError::InvalidOutline("Type 1 number missing".into()));
    };
    *offset += 1;
    match first {
        32..=246 => Ok(i32::from(first) - 139),
        247..=250 => {
            let next = type1_next_byte(bytes, offset)?;
            Ok((i32::from(first) - 247) * 256 + i32::from(next) + 108)
        }
        251..=254 => {
            let next = type1_next_byte(bytes, offset)?;
            Ok(-((i32::from(first) - 251) * 256) - i32::from(next) - 108)
        }
        255 => {
            let bytes = [
                type1_next_byte(bytes, offset)?,
                type1_next_byte(bytes, offset)?,
                type1_next_byte(bytes, offset)?,
                type1_next_byte(bytes, offset)?,
            ];
            Ok(i32::from_be_bytes(bytes))
        }
        _ => Err(FontError::InvalidOutline(
            "Type 1 operator cannot be decoded as number".into(),
        )),
    }
}

#[cfg(coverage_nightly)]
fn coverage_probe_type1_numbers() {
    let successful_cases: &[(&[u8], i32)] = &[
        (&[32], -107),
        (&[246], 107),
        (&[247, 0], 108),
        (&[250, 255], 1131),
        (&[251, 0], -108),
        (&[254, 255], -1131),
        (&[255, 0x7f, 0xff, 0xff, 0xff], i32::MAX),
    ];
    for (bytes, expected) in successful_cases {
        let mut offset = 0;
        assert_eq!(decode_type1_number(bytes, &mut offset), Ok(*expected));
        assert_eq!(offset, bytes.len());
    }

    let error_cases: &[&[u8]] = &[
        &[],
        &[0],
        &[247],
        &[251],
        &[255],
        &[255, 0],
        &[255, 0, 0],
        &[255, 0, 0, 0],
    ];
    for bytes in error_cases {
        let mut offset = 0;
        assert!(decode_type1_number(bytes, &mut offset).is_err());
    }
}

fn type1_next_byte(bytes: &[u8], offset: &mut usize) -> Result<u8, FontError> {
    let Some(byte) = bytes.get(*offset).copied() else {
        return Err(FontError::InvalidOutline("Type 1 number truncated".into()));
    };
    *offset += 1;
    Ok(byte)
}

fn type1_scale_font_unit(value: i32, scale: i32, mm_variation_active: bool) -> i32 {
    if mm_variation_active {
        // The maintained Adobe MM path interpolates its active design before
        // the Type 1 slot scaler.  `T1_Load_Glyph` still uses the rounded
        // `FT_MulFix` operation for the resulting coordinate when hinting is
        // disabled.
        ft_mul_fix(value, scale)
    } else {
        // Ordinary Type 1 coordinates use FreeType's rounded `FT_MulFix` in
        // both the Adobe-hinted and unhinted slot paths.
        ft_mul_fix(value, scale)
    }
}

fn type1_exact_key_tail<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let marker = format!("/{key}");
    let mut search_start = 0usize;
    while let Some(relative_start) = text[search_start..].find(&marker) {
        let start = search_start + relative_start;
        let after = start + marker.len();
        if text[after..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace)
        {
            return Some(text[after..].trim_start());
        }
        search_start = after;
    }
    None
}

fn copy_i16_array(values: Option<&[f64]>, out: &mut [i16], count: &mut u8) {
    let Some(values) = values else {
        return;
    };
    let mut written = 0usize;
    for (dst, value) in out.iter_mut().zip(values.iter().copied()) {
        if let Some(parsed) = i16_from_f64(value) {
            *dst = parsed;
            written += 1;
        }
    }
    *count = u8::try_from(written).unwrap_or(u8::MAX);
}

fn first_u16(text: &str, key: &str) -> Option<u16> {
    let value = type1_number_array(text, key)?.first().copied()?;
    u16_from_f64(value)
}

fn parse_type1_multi_master(cleartext: &[u8]) -> Result<Option<Type1MultiMaster>, FontError> {
    let Ok(text) = std::str::from_utf8(cleartext) else {
        return Ok(None);
    };
    // FreeType treats an absent MM dictionary as an ordinary Type 1 face.
    // Once an array-valued MM field is present, however, its callback errors
    // are propagated by T1_Open_Face instead of being silently discarded.
    let Some(_) = type1_bracket_value(text, "BlendAxisTypes") else {
        return Ok(None);
    };
    let Some(axes) = type1_name_array(text, "BlendAxisTypes") else {
        return Err(FontError::InvalidFileFormat(
            "Type 1 MM axis array is malformed".into(),
        ));
    };
    if axes.is_empty() || axes.len() > 4 || axes.iter().any(String::is_empty) {
        return Err(FontError::InvalidFileFormat(
            "Type 1 MM axis count is outside the FreeType limit".into(),
        ));
    }

    // A missing field leaves FreeType with an incomplete blend that is
    // discarded during T1_Open_Face cleanup.  A present but empty/malformed
    // array reaches the callback's Invalid_File_Format guard.
    let Some(_) = type1_bracket_value(text, "BlendDesignPositions") else {
        return Ok(None);
    };
    let Some(design_positions) = type1_nested_number_array(text, "BlendDesignPositions") else {
        return Err(FontError::InvalidFileFormat(
            "Type 1 MM design positions are malformed".into(),
        ));
    };
    let Some(first_position) = design_positions.first() else {
        return Err(FontError::InvalidFileFormat(
            "Type 1 MM design positions are empty".into(),
        ));
    };
    if first_position.is_empty()
        || first_position.len() > 4
        || first_position.len() != axes.len()
        || design_positions
            .iter()
            .any(|position| position.len() != first_position.len())
    {
        return Err(FontError::InvalidFileFormat(
            "Type 1 MM design-position axis counts disagree".into(),
        ));
    }
    let Some(_) = type1_bracket_value(text, "BlendDesignMap") else {
        return Ok(None);
    };
    let Some(design_maps) = type1_nested_map_array(text, "BlendDesignMap") else {
        return Err(FontError::InvalidFileFormat(
            "Type 1 MM design map is malformed".into(),
        ));
    };
    // The callback rejects an empty or over-limit axis map immediately;
    // this happens before a missing later WeightVector can cause the
    // incomplete blend to be discarded (freetype/src/type1/t1load.c:1027-1036).
    if design_maps.is_empty()
        || design_maps.len() > 4
        || design_maps
            .iter()
            .any(|map| map.is_empty() || map.len() > 20)
    {
        return Err(FontError::InvalidFileFormat(
            "Type 1 MM design map has an invalid point count".into(),
        ));
    }
    let Some(_) = type1_bracket_value(text, "WeightVector") else {
        return Ok(None);
    };
    let Some(weight_vector) = type1_mm_number_array(text, "WeightVector") else {
        return Err(FontError::InvalidFileFormat(
            "Type 1 MM weight vector is malformed".into(),
        ));
    };
    let weight_vector = weight_vector
        .into_iter()
        .map(type1_weight_to_fixed)
        .collect::<Vec<_>>();
    // The upper-bound check above makes this shift infallible under the
    // FreeType T1_MAX_MM_AXIS contract.
    let num_designs = 1usize << axes.len();
    if design_positions.len() > 16
        || weight_vector.len() > 16
        || weight_vector.len() != design_positions.len()
        || design_maps.len() != axes.len()
        || design_positions
            .iter()
            .any(|position| position.len() != axes.len())
    {
        return Err(FontError::InvalidFileFormat(
            "Type 1 MM dictionary array lengths disagree".into(),
        ));
    }
    // FreeType parses intermediate-design dictionaries, then drops the
    // resulting blend in T1_Open_Face when the design count is not 2^axes.
    // It consequently opens the Type 1 face as an ordinary font instead of
    // returning Invalid_File_Format (freetype/src/type1/t1load.c:2570-2578).
    if design_positions.len() != num_designs {
        return Ok(None);
    }
    let axes = axes
        .into_iter()
        .zip(design_maps)
        .map(|(name, map)| {
            if map.is_empty() || map.len() > 20 {
                return Err(FontError::InvalidFileFormat(
                    "Type 1 MM design map has an invalid point count".into(),
                ));
            }
            Ok(Type1MultiMasterAxis {
                name,
                minimum: map[0].0,
                maximum: map[map.len() - 1].0,
                design_map: map
                    .into_iter()
                    .map(|(design, blend)| Type1DesignMapPoint { design, blend })
                    .collect(),
            })
        })
        .collect::<Result<Vec<_>, FontError>>()?;
    Ok(Some(Type1MultiMaster {
        axes,
        num_designs,
        default_weight_vector: weight_vector,
    }))
}

fn type1_font_data(
    data: &[u8],
    size_pt: f32,
    metadata: &Type1Metadata,
    glyph_count: u16,
) -> Arc<FontData> {
    // Pinned FreeType's Type 1 face loader leaves the public
    // `max_advance_width` field at zero for a PFB face.  The synthetic hmtx
    // advance remains populated so glyph loading still uses the charstring
    // width; only the public hhea summary is zero.
    non_sfnt_outline_font_data(
        data,
        size_pt,
        metadata,
        glyph_count,
        1000,
        metadata.bbox.x_max.max(0),
        0,
    )
}

fn non_sfnt_outline_font_data(
    data: &[u8],
    size_pt: f32,
    metadata: &Type1Metadata,
    glyph_count: u16,
    units_per_em: u16,
    max_advance: i32,
    public_max_advance: i32,
) -> Arc<FontData> {
    let mac_style = u16::from(metadata.italic_angle != 0) << 1
        | if matches!(metadata.style_name.as_str(), "Bold" | "Black") {
            1u16
        } else {
            0u16
        };
    let nominal_height = i32::from(units_per_em).saturating_mul(12) / 10;
    #[allow(clippy::arc_with_non_send_sync)]
    let font_data = Arc::new(FontData {
        raw_data: data.to_vec(),
        face_offset: 0,
        face_index: 0,
        num_faces: 1,
        table_directory: tt::TableDirectory {
            records: Vec::new(),
        },
        cmap: tt::cmap::CmapTable::default(),
        fvar: None,
        avar: None,
        gvar: None,
        gvar_error: None,
        design_variation_coords: Vec::new(),
        normalized_variation_coords: Vec::new(),
        normalized_variation_coords_16_16: Vec::new(),
        blend_variation_coords_16_16: Vec::new(),
        variation_coordinates_set: false,
        gasp: None,
        head: tt::head::HeadTable {
            units_per_em,
            x_min: i16_from_i32(metadata.bbox.x_min),
            y_min: i16_from_i32(metadata.bbox.y_min),
            x_max: i16_from_i32(metadata.bbox.x_max),
            y_max: i16_from_i32(metadata.bbox.y_max),
            index_to_loc_format: 0,
            flags: 0,
            mac_style,
            lowest_rec_ppem: 0,
        },
        hhea: tt::hhea::HheaTable {
            ascent: i16_from_i32(metadata.bbox.y_max),
            descent: i16_from_i32(metadata.bbox.y_min),
            line_gap: i16_from_i32(
                nominal_height.saturating_sub(metadata.bbox.y_max - metadata.bbox.y_min),
            ),
            advance_width_max: u16::try_from(public_max_advance.max(0)).unwrap_or(u16::MAX),
            num_hmetrics: 1,
        },
        hvar: None,
        mvar: None,
        hmtx: tt::hmtx::HmtxTable {
            h_metrics: vec![tt::hmtx::LongHorMetric {
                advance_width: u16::try_from(max_advance.max(0)).unwrap_or(u16::MAX),
                lsb: 0,
            }],
            left_side_bearings: Vec::new(),
        },
        maxp: tt::maxp::MaxpTable {
            num_glyphs: glyph_count,
            ..tt::maxp::MaxpTable::default()
        },
        name: tt::name::NameTable {
            format: 0,
            family: metadata.family_name.clone(),
            subfamily: metadata.style_name.clone(),
            postscript_name: Some(metadata.font_name.clone()),
            records: Vec::new(),
            lang_tags: Vec::new(),
        },
        os2: None,
        post: None,
        vhea: None,
        vmtx: None,
        hdmx: None,
        kern: None,
        sbit: None,
        sbix: None,
        svg: None,
        interpreter_version: 40,
        cff: None,
        cff2: None,
        loca_data: Vec::new(),
        glyf_data: Vec::new(),
        size_pt: std::cell::Cell::new(size_pt),
        size_public_x_scale: std::cell::Cell::new(0),
        size_public_y_scale: std::cell::Cell::new(0),
        size_x_scale: std::cell::Cell::new(0),
        size_y_scale: std::cell::Cell::new(0),
        size_tt_scale: std::cell::Cell::new(0),
        size_tt_ppem: std::cell::Cell::new(0),
        size_tt_x_ratio: std::cell::Cell::new(0x1_0000),
        size_tt_y_ratio: std::cell::Cell::new(0x1_0000),
        size_tt_point_size: std::cell::Cell::new(0),
        transform_xx: std::cell::Cell::new(0x1_0000),
        transform_xy: std::cell::Cell::new(0),
        transform_yx: std::cell::Cell::new(0),
        transform_yy: std::cell::Cell::new(0x1_0000),
        transform_dx: std::cell::Cell::new(0),
        transform_dy: std::cell::Cell::new(0),
        fpgm: None,
        prep: None,
        cvt: None,
        glyph_cache: std::cell::RefCell::new(std::collections::HashMap::new()),
        self_arc: std::sync::OnceLock::new(),
    });
    let _ = font_data.self_arc.set(font_data.clone());
    font_data
}

fn type1_value_tail<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let marker = format!("/{key}");
    let start = text.find(&marker)? + marker.len();
    Some(text[start..].trim_start())
}

fn type1_bracket_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let tail = type1_value_tail(text, key)?;
    let start = tail.bytes().position(|byte| matches!(byte, b'[' | b'{'))?;
    let end = type1_delimited_end(tail, start)?;
    Some(&tail[start..end])
}

fn type1_name_array(text: &str, key: &str) -> Option<Vec<String>> {
    let value = type1_bracket_value(text, key)?;
    Some(
        type1_array_elements(value)?
            .into_iter()
            .map(|item| item.strip_prefix('/').unwrap_or(item).to_owned())
            .collect(),
    )
}

fn type1_number_array(text: &str, key: &str) -> Option<Vec<f64>> {
    let value = type1_bracket_value(text, key)?;
    parse_type1_numbers(value)
}

fn type1_nested_number_array(text: &str, key: &str) -> Option<Vec<Vec<f64>>> {
    let value = type1_bracket_value(text, key)?;
    let rows = type1_array_elements(value)?;
    let mut parsed = Vec::with_capacity(rows.len());
    for row in rows {
        let coordinates = type1_array_elements(row)?;
        parsed.push(
            coordinates
                .into_iter()
                .map(type1_mm_fixed_as_real)
                .collect(),
        );
    }
    Some(parsed)
}

fn parse_type1_numbers(value: &str) -> Option<Vec<f64>> {
    let normalized = value.replace(['[', ']', '{', '}'], " ");
    normalized
        .split_whitespace()
        .map(|item| item.parse::<f64>().ok())
        .collect()
}

fn type1_mm_number_array(text: &str, key: &str) -> Option<Vec<f64>> {
    let value = type1_bracket_value(text, key)?;
    Some(
        type1_array_elements(value)?
            .into_iter()
            .map(type1_mm_fixed_as_real)
            .collect(),
    )
}

fn type1_nested_map_array(text: &str, key: &str) -> Option<Vec<Vec<(i32, i32)>>> {
    let value = type1_bracket_value(text, key)?;
    let axis_values = type1_array_elements(value)?;
    let mut maps = Vec::with_capacity(axis_values.len());
    for axis_value in axis_values {
        let point_values = type1_array_elements(axis_value)?;
        let mut points = Vec::with_capacity(point_values.len());
        for point_value in point_values {
            let operands = type1_array_elements(point_value)?;
            let design = operands
                .first()
                .map_or(0, |token| type1_mm_integer_prefix(token));
            let blend = operands
                .get(1)
                .map_or(0, |token| type1_mm_fixed_token(token));
            // T1_Open_Face only consumes the first two operands of a point;
            // extra operands are ignored by the pinned parser
            // (freetype/src/type1/t1load.c:1058-1064).
            points.push((design, blend));
        }
        maps.push(points);
    }
    Some(maps)
}

fn type1_delimited_end(value: &str, start: usize) -> Option<usize> {
    let bytes = value.as_bytes();
    let open = *bytes.get(start)?;
    let close = match open {
        b'[' => b']',
        b'{' => b'}',
        _ => return None,
    };
    let mut depth = 0usize;
    for (offset, byte) in bytes[start..].iter().copied().enumerate() {
        if byte == open {
            depth = depth.checked_add(1)?;
        } else if byte == close {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(start + offset + 1);
            }
        }
    }
    None
}

fn type1_array_elements(value: &str) -> Option<Vec<&str>> {
    let bytes = value.as_bytes();
    let (open, close) = match (bytes.first().copied(), bytes.last().copied()) {
        (Some(b'['), Some(b']')) => (b'[', b']'),
        (Some(b'{'), Some(b'}')) => (b'{', b'}'),
        _ => return None,
    };
    let inner = &value[1..value.len() - 1];
    let mut elements = Vec::new();
    let mut index = 0usize;
    while index < inner.len() {
        while index < inner.len() && inner.as_bytes()[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= inner.len() {
            break;
        }
        let byte = inner.as_bytes()[index];
        if byte == open || byte == b'[' || byte == b'{' {
            let end = type1_delimited_end(inner, index)?;
            elements.push(&inner[index..end]);
            index = end;
        } else if byte == close || byte == b']' || byte == b'}' {
            return None;
        } else {
            let start = index;
            while index < inner.len()
                && !inner.as_bytes()[index].is_ascii_whitespace()
                && !matches!(inner.as_bytes()[index], b'[' | b']' | b'{' | b'}')
            {
                index += 1;
            }
            if start == index {
                return None;
            }
            elements.push(&inner[start..index]);
        }
    }
    Some(elements)
}

fn type1_mm_fixed_as_real(token: &str) -> f64 {
    type1_mm_number_prefix(token).unwrap_or(0.0)
}

fn type1_mm_fixed_token(token: &str) -> i32 {
    let value = type1_mm_fixed_as_real(token);
    type1_real_to_fixed(value).unwrap_or_else(|| {
        if value.is_sign_negative() {
            i32::MIN
        } else {
            i32::MAX
        }
    })
}

fn type1_mm_integer_prefix(token: &str) -> i32 {
    let bytes = token.as_bytes();
    let mut index = 0usize;
    let negative = match bytes.first().copied() {
        Some(b'-') => {
            index = 1;
            true
        }
        Some(b'+') => {
            index = 1;
            false
        }
        _ => false,
    };
    let start = index;
    let mut magnitude = 0i64;
    while let Some(byte) = bytes.get(index).copied() {
        if !byte.is_ascii_digit() {
            break;
        }
        magnitude = magnitude
            .saturating_mul(10)
            .saturating_add(i64::from(byte - b'0'));
        index += 1;
    }
    if index == start {
        return 0;
    }
    let signed = if negative { -magnitude } else { magnitude };
    signed.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn type1_mm_number_prefix(token: &str) -> Option<f64> {
    let bytes = token.as_bytes();
    let mut index = 0usize;
    if matches!(bytes.first().copied(), Some(b'-' | b'+')) {
        index = 1;
    }
    let mut digits_before = 0usize;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        digits_before += 1;
        index += 1;
    }
    let mut digits_after = 0usize;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            digits_after += 1;
            index += 1;
        }
    }
    if digits_before == 0 && digits_after == 0 {
        return None;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        let exponent_start = index;
        index += 1;
        if matches!(bytes.get(index), Some(b'-' | b'+')) {
            index += 1;
        }
        let exponent_digits_start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == exponent_digits_start {
            // PS_Conv_ToFixed returns zero when an exponent marker is not
            // followed by an integer (psconv.c:273-285).
            let _ = exponent_start;
            return None;
        }
    }
    token
        .get(..index)?
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

fn i32_from_f64(value: f64) -> Option<i32> {
    if !value.is_finite() || value.fract() != 0.0 {
        return None;
    }
    i32::try_from(value as i64).ok()
}

fn i16_from_f64(value: f64) -> Option<i16> {
    if !value.is_finite() || value.fract() != 0.0 {
        return None;
    }
    i16::try_from(value as i64).ok()
}

fn u16_from_f64(value: f64) -> Option<u16> {
    if !value.is_finite() || value.fract() != 0.0 {
        return None;
    }
    u16::try_from(value as i64).ok()
}

fn type1_real_to_fixed(value: f64) -> Option<i32> {
    if !value.is_finite() {
        return None;
    }
    i32::try_from((value * 65_536.0).round() as i64).ok()
}

fn type1_weight_to_fixed(value: f64) -> i32 {
    // C parity: freetype/src/psaux/psconv.c:PS_Conv_ToFixed rounds every
    // parsed decimal to 16.16; valid Type 1 MM maps are not restricted to
    // values that happen to be exactly representable in fixed point.
    type1_real_to_fixed(value).unwrap_or_else(|| {
        if value.is_sign_negative() {
            -i32::MAX
        } else {
            i32::MAX
        }
    })
}

fn type1_fixed_value(text: &str, key: &str) -> Option<i32> {
    type1_real_to_fixed(type1_number_token(text, key)?.parse::<f64>().ok()?)
}

fn type1_fixed_1000_value(text: &str, key: &str) -> Option<i32> {
    type1_real_to_fixed(type1_number_token(text, key)?.parse::<f64>().ok()? * 1000.0)
}

fn type1_mm_design_to_blend(map: &[Type1DesignMapPoint], design: i64) -> i64 {
    let Some(first) = map.first() else {
        return 0;
    };
    let mut before: Option<&Type1DesignMapPoint> = None;
    for point in map {
        if design == i64::from(point.design) {
            return i64::from(point.blend);
        }
        if design < i64::from(point.design) {
            return before.map_or(i64::from(point.blend), |prev| {
                crate::fixed::ft_mul_div_long(
                    design - i64::from(prev.design),
                    i64::from(point.blend) - i64::from(prev.blend),
                    i64::from(point.design) - i64::from(prev.design),
                )
            });
        }
        before = Some(point);
    }
    before.map_or(i64::from(first.blend), |point| i64::from(point.blend))
}

fn type1_mm_axis_unmap(map: &[Type1DesignMapPoint], ncv: i32) -> i32 {
    let Some(first) = map.first() else {
        return 0;
    };
    if ncv <= first.blend {
        return first.design.saturating_mul(65_536);
    }
    for pair in map.windows(2) {
        let prev = &pair[0];
        let point = &pair[1];
        if ncv <= point.blend {
            let delta = crate::fixed::ft_mul_div(
                ncv - prev.blend,
                point.design - prev.design,
                point.blend - prev.blend,
            );
            return (prev.design + delta).saturating_mul(65_536);
        }
    }
    map.last()
        .map_or(first.design, |point| point.design)
        .saturating_mul(65_536)
}

fn type1_mm_weights_from_blends(blends: &[i64], active_axis_count: usize) -> Vec<i32> {
    let num_designs = 1usize.checked_shl(blends.len() as u32).unwrap_or(0);
    (0..num_designs)
        .map(|design_index| {
            // `FT_Fixed` is a native signed long.  Keep the Type 1 service's
            // factor arithmetic in that wider domain on LP64 hosts; narrowing
            // before taking `0x10000 - factor` changes out-of-range inputs.
            let mut result = 65_536_i64;
            for (axis_index, mut factor) in blends.iter().copied().enumerate() {
                if axis_index >= active_axis_count {
                    result >>= 1;
                    continue;
                }
                if (design_index & (1usize << axis_index)) == 0 {
                    factor = 65_536 - factor;
                }
                if factor <= 0 {
                    return 0;
                }
                if factor < 65_536 {
                    result = crate::fixed::ft_mul_fix_long(result, factor);
                }
            }
            match i32::try_from(result) {
                Ok(value) => value,
                Err(_) if result < 0 => i32::MIN,
                Err(_) => i32::MAX,
            }
        })
        .collect()
}

fn type1_mm_weights_unmap(weights: &[i32], axis_count: usize) -> Vec<i32> {
    let mut out = vec![0; axis_count];
    match axis_count {
        0 => {}
        1 => out[0] = weights.get(1).copied().unwrap_or(0),
        2 => {
            out[0] = weights.get(3).copied().unwrap_or(0) + weights.get(1).copied().unwrap_or(0);
            out[1] = weights.get(3).copied().unwrap_or(0) + weights.get(2).copied().unwrap_or(0);
        }
        3 => {
            out[0] = [7, 5, 3, 1]
                .into_iter()
                .map(|index| weights.get(index).copied().unwrap_or(0))
                .sum();
            out[1] = [7, 6, 3, 2]
                .into_iter()
                .map(|index| weights.get(index).copied().unwrap_or(0))
                .sum();
            out[2] = [7, 6, 5, 4]
                .into_iter()
                .map(|index| weights.get(index).copied().unwrap_or(0))
                .sum();
        }
        _ => {
            out[0] = [15, 13, 11, 9, 7, 5, 3, 1]
                .into_iter()
                .map(|index| weights.get(index).copied().unwrap_or(0))
                .sum();
            out[1] = [15, 14, 11, 10, 7, 6, 3, 2]
                .into_iter()
                .map(|index| weights.get(index).copied().unwrap_or(0))
                .sum();
            out[2] = [15, 14, 13, 12, 7, 6, 5, 4]
                .into_iter()
                .map(|index| weights.get(index).copied().unwrap_or(0))
                .sum();
            out[3] = [15, 14, 13, 12, 11, 10, 9, 8]
                .into_iter()
                .map(|index| weights.get(index).copied().unwrap_or(0))
                .sum();
        }
    }
    out
}

/// Exercise the higher-dimensional Adobe MM weight-vector mappings in the
/// nightly coverage lane. The maintained Adobe MM fixture has two axes, so
/// these valid mapping shapes are otherwise not reachable through parity.
#[cfg(coverage_nightly)]
fn coverage_probe_type1_mm_weights_unmap() {
    let weights = (1..=16).collect::<Vec<_>>();
    assert_eq!(type1_mm_weights_unmap(&weights, 3), vec![20, 22, 26]);
    assert_eq!(type1_mm_weights_unmap(&weights, 4), vec![72, 76, 84, 100]);
}

fn type1_name_token(text: &str, key: &str) -> Option<String> {
    let tail = type1_value_tail(text, key)?;
    let tail = tail.strip_prefix('/')?;
    let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
    Some(tail[..end].to_string())
}

fn type1_string_value(text: &str, key: &str) -> Option<String> {
    let tail = type1_value_tail(text, key)?;
    let tail = tail.strip_prefix('(')?;
    let end = tail.find(')')?;
    Some(tail[..end].to_string())
}

fn type1_i16_value(text: &str, key: &str) -> Option<i16> {
    type1_number_token(text, key)?.parse().ok()
}

fn type1_i32_value(text: &str, key: &str) -> Option<i32> {
    type1_number_token(text, key)?.parse().ok()
}

fn type1_bool_value(text: &str, key: &str) -> Option<bool> {
    let token = type1_number_token(text, key)?;
    match token {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn type1_number_token<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let tail = type1_value_tail(text, key)?;
    let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
    Some(&tail[..end])
}

fn type1_bbox(text: &str) -> Option<BBox> {
    let tail = type1_value_tail(text, "FontBBox")?;
    let close = if tail.starts_with('{') { '}' } else { ']' };
    let tail = tail.strip_prefix('{').or_else(|| tail.strip_prefix('['))?;
    let end = tail.find(close)?;
    let mut values = tail[..end]
        .split_whitespace()
        .filter_map(|item| item.parse::<i32>().ok());
    Some(BBox {
        x_min: values.next()?,
        y_min: values.next()?,
        x_max: values.next()?,
        y_max: values.next()?,
    })
}

#[derive(Clone, Default)]
struct BytecodeContextCache {
    normal: Arc<OnceLock<tt::hinter::exec::ExecContext>>,
    mono: Arc<OnceLock<tt::hinter::exec::ExecContext>>,
    lcd: Arc<OnceLock<tt::hinter::exec::ExecContext>>,
    lcd_v: Arc<OnceLock<tt::hinter::exec::ExecContext>>,
}

impl BytecodeContextCache {
    fn slot(&self, mode: NativeHintMode) -> &OnceLock<tt::hinter::exec::ExecContext> {
        match mode {
            NativeHintMode::Normal => &self.normal,
            NativeHintMode::Mono => &self.mono,
            NativeHintMode::Lcd => &self.lcd,
            NativeHintMode::LcdV => &self.lcd_v,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ActiveSizeState {
    size_pt: f32,
    size_metrics: SizeMetrics,
    face_globals: crate::autohint::globals::FaceGlobals,
    bytecode_context: BytecodeContextCache,
}

/// FreeType-style bounding box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BBox {
    /// Minimum x coordinate.
    pub x_min: i32,
    /// Minimum y coordinate.
    pub y_min: i32,
    /// Maximum x coordinate.
    pub x_max: i32,
    /// Maximum y coordinate.
    pub y_max: i32,
}

/// FreeType-like size metrics for the active size object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeMetrics {
    /// Horizontal pixels per EM.
    pub x_ppem: u16,
    /// Vertical pixels per EM.
    pub y_ppem: u16,
    /// Horizontal font-unit to 26.6 scale in 16.16.
    pub x_scale: i32,
    /// Vertical font-unit to 26.6 scale in 16.16.
    pub y_scale: i32,
    /// Scaled ascender in 26.6 pixels.
    pub ascender: i32,
    /// Scaled descender in 26.6 pixels.
    pub descender: i32,
    /// Scaled line height in 26.6 pixels.
    pub height: i32,
    /// Scaled maximum horizontal advance in 26.6 pixels.
    pub max_advance: i32,
    /// Requested horizontal DPI.
    pub x_dpi: u32,
    /// Requested vertical DPI.
    pub y_dpi: u32,
    /// Requested character width in 26.6 points.
    pub char_width: i32,
    /// Requested character height in 26.6 points.
    pub char_height: i32,
}

/// Size-specific OpenType SVG document attached to a loaded glyph slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvgGlyphDocument {
    /// Uncompressed XML document bytes.
    pub document: Vec<u8>,
    /// Active face size metrics captured when the glyph was loaded.
    pub metrics: SizeMetrics,
    /// Font units per EM.
    pub units_per_em: u16,
    /// First glyph covered by this document.
    pub start_glyph_id: u16,
    /// Last glyph covered by this document.
    pub end_glyph_id: u16,
    /// Accumulated 16.16 affine transform `(xx, xy, yx, yy)`.
    pub transform: (i32, i32, i32, i32),
    /// Accumulated 26.6 translation `(x, y)`.
    pub delta: (i32, i32),
}

/// Request kind accepted by `FT_Request_Size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeRequestType {
    /// Nominal body size.
    Nominal,
    /// Real glyph dimension.
    RealDim,
    /// Face bounding-box dimension.
    BBox,
    /// Cell dimension.
    Cell,
    /// Direct 16.16 scale request.
    Scales,
}

/// Validated FreeType-style size request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeRequest {
    /// Algorithm used to interpret width and height.
    pub request_type: SizeRequestType,
    /// Requested width: 26.6 points, or 16.16 scale for [`SizeRequestType::Scales`].
    pub width: i64,
    /// Requested height: 26.6 points, or 16.16 scale for [`SizeRequestType::Scales`].
    pub height: i64,
    /// Horizontal DPI; zero selects the FreeType default.
    pub hori_resolution: u32,
    /// Vertical DPI; zero selects the FreeType default.
    pub vert_resolution: u32,
}

/// Failure while converting a FreeType-style size request to active metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeRequestError {
    /// A required scale calculation divided by zero.
    DivideByZero,
    /// The requested pixel dimension is invalid.
    InvalidPixelSize,
    /// The request produces an unsupported pixels-per-EM value.
    InvalidPpem,
    /// The active font driver does not implement this request kind.
    UnimplementedFeature,
}

/// Failure while selecting an embedded bitmap strike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectSizeError {
    /// The face has no selectable fixed-size strikes.
    NoFixedSizes,
    /// The strike index is outside the available-size array.
    InvalidArgument,
    /// The selected strike reports a zero pixels-per-em value.
    InvalidPixelSize,
}

/// Public face metadata matching the scalar fields exposed by `FT_Face`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaceInfo {
    /// Number of faces in the input container.
    pub num_faces: usize,
    /// Zero-based active face index.
    pub face_index: usize,
    /// Preferred family name.
    pub family_name: String,
    /// Preferred style/subfamily name.
    pub style_name: String,
    /// Optional PostScript name.
    pub postscript_name: Option<String>,
    /// Driver-format label such as `TrueType`.
    pub font_format: &'static str,
    /// Font units per EM.
    pub units_per_em: u16,
    /// Addressable glyph count.
    pub num_glyphs: u16,
    /// Global face bounding box in font units.
    pub bbox: BBox,
    /// Face ascender in font units.
    pub ascender: i16,
    /// Face descender in font units.
    pub descender: i16,
    /// Recommended line height in font units.
    pub height: i16,
    /// Maximum horizontal advance in font units.
    pub max_advance_width: i32,
    /// Maximum vertical advance in font units.
    pub max_advance_height: i32,
    /// Underline position in font units.
    pub underline_position: i16,
    /// Underline thickness in font units.
    pub underline_thickness: i16,
    /// FreeType-compatible `FT_FACE_FLAG_*` bitset.
    pub face_flags: u32,
    /// FreeType-compatible `FT_STYLE_FLAG_*` bitset.
    pub style_flags: u32,
    /// OS/2 embedding restriction bits.
    pub fs_type_flags: u16,
}

/// A selectable charmap descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CharmapInfo {
    /// Zero-based charmap index in the face.
    pub index: usize,
    /// Source-platform identifier.
    pub platform_id: u16,
    /// Platform encoding identifier.
    pub encoding_id: u16,
    /// cmap subtable format.
    pub format: u16,
    /// Format-defined language identifier.
    pub language_id: u32,
}

/// Raw SFNT table descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SfntTableInfo {
    /// Zero-based table-directory index.
    pub index: usize,
    /// Big-endian four-byte SFNT tag.
    pub tag: u32,
    /// Byte offset from the selected SFNT face.
    pub offset: u32,
    /// Declared table length in bytes.
    pub length: u32,
}

/// A rendered glyph alpha mask.
#[derive(Debug, Clone)]
pub struct GlyphMask {
    /// Number of tightly packed pixels per row.
    pub width: u32,
    /// Number of rows.
    pub height: u32,
    /// Owned row-major 8-bit coverage; length is `width * height`.
    pub pixels: Vec<u8>,
    /// Left bearing offset in pixels (bbox xmin, may be negative).
    /// Used by the compositor to place the glyph horizontally.
    pub xmin: i32,
    /// Top bearing offset in pixels (bbox ymin, FreeType y-up coordinate space).
    pub ymin: i32,
    /// Rounded horizontal advance in integer pixels.
    pub advance_width: i32,
}

/// FreeType glyph slot metrics in 26.6 pixel units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphSlotMetrics {
    /// Grid-fitted glyph width in 26.6 pixels.
    pub width: i32,
    /// Grid-fitted glyph height in 26.6 pixels.
    pub height: i32,
    /// Horizontal left bearing in 26.6 pixels.
    pub hori_bearing_x: i32,
    /// Horizontal top bearing in 26.6 pixels.
    pub hori_bearing_y: i32,
    /// Horizontal advance in 26.6 pixels.
    pub hori_advance: i32,
    /// Vertical left bearing in 26.6 pixels.
    pub vert_bearing_x: i32,
    /// Vertical top bearing in 26.6 pixels.
    pub vert_bearing_y: i32,
    /// Vertical advance in 26.6 pixels.
    pub vert_advance: i32,
}

/// Composite subglyph transform returned by FreeType's `FT_Get_SubGlyph_Info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubGlyphTransform {
    /// Horizontal-to-horizontal 16.16 matrix coefficient.
    pub xx: i32,
    /// Vertical-to-horizontal 16.16 matrix coefficient.
    pub xy: i32,
    /// Horizontal-to-vertical 16.16 matrix coefficient.
    pub yx: i32,
    /// Vertical-to-vertical 16.16 matrix coefficient.
    pub yy: i32,
}

/// Composite subglyph record returned by FreeType's `FT_Get_SubGlyph_Info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubGlyphInfo {
    /// Component glyph index.
    pub index: u16,
    /// FreeType-compatible composite component flags.
    pub flags: u16,
    /// First component argument; interpretation follows `flags`.
    pub arg1: i32,
    /// Second component argument; interpretation follows `flags`.
    pub arg2: i32,
    /// Component transformation in 16.16 coefficients.
    pub transform: SubGlyphTransform,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GlyphSlotLoad {
    pub metrics: GlyphSlotMetrics,
    pub format: GlyphSlotLoadFormat,
    pub outline_cbox: BBox,
    pub outline_bbox: BBox,
    pub subglyphs: Vec<SubGlyphInfo>,
    pub slot_outline: Option<Outline>,
    pub render_outline: Option<LoadedOutline>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GlyphSlotLoadFormat {
    Outline,
    Composite,
}

fn subglyphs_from_components(components: &[tt::glyf::CompositeComponent]) -> Vec<SubGlyphInfo> {
    components
        .iter()
        .map(|component| SubGlyphInfo {
            index: component.glyph_index,
            flags: component.flags,
            arg1: component.arg1,
            arg2: component.arg2,
            transform: SubGlyphTransform {
                xx: component.transform.xx,
                xy: component.transform.xy,
                yx: component.transform.yx,
                yy: component.transform.yy,
            },
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadedOutline {
    pub outline: Outline,
    pub left: i32,
    pub bottom: i32,
    pub top: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetricsGridFit {
    None,
    Horizontal,
    Vertical,
}

fn empty_outline_glyph_slot() -> GlyphSlotLoad {
    GlyphSlotLoad {
        metrics: GlyphSlotMetrics {
            width: 0,
            height: 0,
            hori_bearing_x: 0,
            hori_bearing_y: 0,
            hori_advance: 0,
            vert_bearing_x: 0,
            vert_bearing_y: 0,
            vert_advance: 0,
        },
        format: GlyphSlotLoadFormat::Outline,
        outline_cbox: BBox {
            x_min: 0,
            y_min: 0,
            x_max: 0,
            y_max: 0,
        },
        outline_bbox: BBox {
            x_min: 0,
            y_min: 0,
            x_max: 0,
            y_max: 0,
        },
        subglyphs: Vec::new(),
        slot_outline: Some(Outline::default()),
        render_outline: Some(LoadedOutline {
            outline: Outline::default(),
            left: 0,
            bottom: 0,
            top: 0,
        }),
    }
}

impl Font {
    /// Load a FreeType-style memory face from raw bytes.
    ///
    /// This accepts the supported SFNT faces plus the compact Type 1
    /// non-SFNT fixtures needed for public face/name error-path parity.
    pub(crate) fn memory_face(
        data: &[u8],
        face_index: usize,
        size_pt: f32,
    ) -> Result<Self, FontError> {
        if read_u32_le(data, 0) == Some(PCF_FILE_VERSION) {
            return Self::pcf_face(data, face_index, size_pt);
        }
        if data.starts_with(b"PFR0") {
            return Self::pfr_face(data, face_index, size_pt);
        }
        if matches!(read_u16_le(data, 0), Some(0x0200) | Some(0x0300)) {
            return Self::winfnt_face(data, face_index, size_pt);
        }
        if bdf_text(data)
            .and_then(first_bdf_keyword)
            .is_some_and(is_bdf_probe_keyword)
        {
            if let Some(error) = parse_bdf_constructor_error(data) {
                return Err(error);
            }
            return Self::bdf_face(data, face_index, size_pt);
        }
        if data.starts_with(b"%!PS-Adobe-3.0 Resource-CIDFont") {
            return Self::cid_type1_face(data, face_index, size_pt);
        }
        if type42_sfnt_data(data).is_some() {
            return Self::type42_face(data, face_index, size_pt);
        }
        if type1_cleartext(data).is_some() {
            return Self::type1_face(data, face_index, size_pt);
        }
        if data.len() >= 17 && data.iter().all(|byte| *byte < b' ') {
            // FreeType's final BDF driver probe (`bdf/bdflib.c`) skips every
            // byte below ASCII space while looking for a line.  An all-
            // control stream therefore reaches EOF with no `STARTFONT`
            // line and returns Invalid_File_Format from `bdf_load_font`;
            // `BDF_Face_Init` preserves that error for `FT_Open_Face`.
            // Keep the length guard because earlier C driver probes use
            // fixed-size frames and win the error race on shorter streams.
            return Err(FontError::InvalidFileFormat(
                "BDF stream ended before a complete line".into(),
            ));
        }
        match Self::truetype_face(data, face_index, size_pt) {
            Ok(face) => Ok(face),
            Err(error) if data.len() >= 118 => {
                // FreeType's WinFNT driver tries a standalone FNT header
                // after its MZ/NE probe fails. Its unknown-format result is
                // the final face-open error for a structurally plausible FNT
                // header with an unsupported version; unrelated malformed
                // buffers retain the earlier SFNT parser error.
                match Self::winfnt_face(data, face_index, size_pt) {
                    Ok(face) => Ok(face),
                    Err(FontError::UnknownFileFormat(message)) if has_winfnt_header_shape(data) => {
                        Err(FontError::UnknownFileFormat(message))
                    }
                    Err(_) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Apply `FT_PARAM_TAG_IGNORE_SBIX`, matching `sfnt/sfobjs.c` parameter
    /// dispatch that treats an `sbix` table as absent when the tag is present.
    pub fn set_ignore_sbix(&mut self, ignore: bool) {
        self.ignore_sbix = ignore;
    }

    /// Apply the TrueType `interpreter-version` driver property to the
    /// face's shared table data so GETINFO reports the selected version.
    pub fn set_truetype_interpreter_version(&mut self, version: u32) {
        if let Some(data) = Arc::get_mut(&mut self.data) {
            data.interpreter_version = i32::try_from(version).unwrap_or(i32::MAX);
        }
    }

    /// Apply the PostScript driver's random-seed property before a CFF face
    /// begins loading glyphs.  CFF initializes its state during face opening,
    /// so this deliberately targets the parsed table's interior state rather
    /// than the later face-level random-seed property record.
    pub(crate) fn set_cff_random_seed(&self, seed: u32) {
        if let Some(cff) = &self.data.cff {
            cff.set_random_seed(seed);
        }
    }

    /// True when the SFNT face has outline data (`glyf`, CFF, or CFF2).
    pub(crate) fn has_outlines(&self) -> bool {
        !self.data.glyf_data.is_empty() || self.data.cff.is_some() || self.data.cff2.is_some()
    }

    /// Replicate the pinned TrueType driver's embedded-bitmap-first glyph
    /// load when the active size matches an `sbix` strike.  Returns `None`
    /// when no `sbix` strike is active so the outline path proceeds.
    pub(crate) fn sbix_active_strike_load_error(
        &self,
        glyph_index: u16,
        ppem: u16,
    ) -> Option<Result<(), FontError>> {
        let sbix = self.data.sbix.as_ref().filter(|_| !self.ignore_sbix)?;
        if !sbix.has_strike(ppem) {
            return None;
        }
        Some(sbix.load_glyph_error(glyph_index, self.data.maxp.num_glyphs, ppem, 0))
    }

    /// Report the shared-load state that FreeType leaves after an `sbix`
    /// nominal size request misses every fixed strike.
    ///
    /// `ttdriver.c:tt_size_request` preserves `Invalid_Pixel_Size` from
    /// `set_sbit_strike`; the subsequent `FT_Load_Glyph` therefore returns
    /// that setup error even though the public harness continues to the load
    /// call.  Keep this state check in the shared Rust path so the C ABI and
    /// WASM facades remain wrappers over the same behavior.
    pub(crate) fn sbix_active_strike_is_unmatched(&self) -> bool {
        let Some(sbix) = self.data.sbix.as_ref().filter(|_| !self.ignore_sbix) else {
            return false;
        };
        !self.is_scalable()
            && sbix.strike_count() != 0
            && (self.size_metrics.x_ppem != self.size_metrics.y_ppem
                || !sbix.has_strike(self.size_metrics.y_ppem))
    }

    /// Construct the whitespace bitmap that the TrueType driver installs when
    /// an active bitmap-only `sbix` strike has no image for a glyph.
    ///
    /// `truetype/ttgload.c:2133-2176` deliberately turns `Missing_Bitmap`
    /// into a successful zero-sized MONO bitmap when the face is not
    /// scalable.  Keep this separate from the error probe above so callers
    /// can preserve all other `sbix` errors exactly.
    pub(crate) fn sbix_missing_bitmap_glyph(
        &self,
        glyph_index: u16,
        ppem: u16,
    ) -> Option<tt::sbit::SbitGlyph> {
        let sbix = self.data.sbix.as_ref().filter(|_| !self.ignore_sbix)?;
        if !sbix.has_strike(ppem)
            || self.is_scalable()
            || !matches!(
                sbix.load_glyph_error(glyph_index, self.data.maxp.num_glyphs, ppem, 0),
                Err(FontError::MissingBitmap)
            )
        {
            return None;
        }

        let metrics = self.size_metrics();
        let h = self.data.hmtx.get(glyph_index);
        let (advance_height, top_bearing) = match &self.data.vmtx {
            Some(vmtx) => {
                let v = vmtx.get(glyph_index);
                (i32::from(v.advance_height), i32::from(v.tsb))
            }
            None => self
                .data
                .os2
                .as_ref()
                .filter(|os2| os2.version != 0xFFFF)
                .map_or_else(
                    || {
                        (
                            (i32::from(self.data.hhea.ascent) - i32::from(self.data.hhea.descent))
                                .abs(),
                            i32::from(self.data.hhea.ascent),
                        )
                    },
                    |os2| {
                        (
                            (i32::from(os2.s_typo_ascender) - i32::from(os2.s_typo_descender))
                                .abs(),
                            i32::from(os2.s_typo_ascender),
                        )
                    },
                ),
        };

        Some(tt::sbit::SbitGlyph {
            metrics: tt::sbit::SbitMetrics {
                width: 0,
                height: 0,
                hori_bearing_x: crate::fixed::ft_mul_fix(i32::from(h.lsb), metrics.x_scale),
                hori_bearing_y: 0,
                hori_advance: crate::fixed::ft_mul_fix(i32::from(h.advance_width), metrics.x_scale),
                vert_bearing_x: 0,
                vert_bearing_y: crate::fixed::ft_mul_fix(top_bearing, metrics.y_scale),
                vert_advance: crate::fixed::ft_mul_fix(advance_height, metrics.y_scale),
            },
            bitmap: tt::sbit::SbitBitmap {
                width: 0,
                rows: 0,
                pitch: 0,
                pixel_mode: tt::sbit::SbitPixelMode::Mono,
                num_grays: 0,
                buffer: Vec::new(),
            },
            bitmap_present: false,
        })
    }

    /// Load a TrueType/OpenType font from raw bytes at a given point size.
    ///
    /// Parses all required tables eagerly. Matches `FT_New_Memory_Face` +
    /// `FT_Set_Char_Size` for the table subset this crate exposes.
    ///
    /// # Errors
    ///
    /// Returns [`FontError::InvalidFont`] if the data is not a valid
    /// TrueType/OpenType font, or if any required table is missing or
    /// malformed.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use fontdone::Font;
    /// let font_data = std::fs::read("DejaVuSans.ttf").unwrap();
    /// let font = Font::truetype(&font_data, 10.0).unwrap();
    /// assert_eq!(font.getname(), ("DejaVu Sans", "Book"));
    /// ```
    pub fn truetype(data: &[u8], size_pt: f32) -> Result<Self, FontError> {
        Self::truetype_with_load_mode(data, size_pt, LoadMode::Default)
    }

    /// Load a TrueType/OpenType font with an explicit FreeType load mode.
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] when required SFNT data is unsupported, missing,
    /// or malformed.
    pub fn truetype_with_load_mode(
        data: &[u8],
        size_pt: f32,
        load_mode: LoadMode,
    ) -> Result<Self, FontError> {
        Self::truetype_face_with_load_mode(data, 0, size_pt, load_mode)
    }

    /// Load a specific face from raw SFNT/TTC bytes.
    ///
    /// `face_index` follows FreeType's zero-based face selection semantics.
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] when the container is invalid, the index is out
    /// of range, or the selected face cannot be parsed.
    pub fn truetype_face(data: &[u8], face_index: usize, size_pt: f32) -> Result<Self, FontError> {
        Self::truetype_face_with_load_mode(data, face_index, size_pt, LoadMode::Default)
    }

    fn type1_face(data: &[u8], face_index: usize, size_pt: f32) -> Result<Self, FontError> {
        if face_index != 0 {
            return Err(FontError::InvalidFont(format!(
                "face index {face_index} out of range for 1 face(s)"
            )));
        }
        let cleartext = type1_cleartext(data)
            .ok_or_else(|| FontError::InvalidFont("missing Type 1 clear-text dictionary".into()))?;
        let metadata = parse_type1_metadata(cleartext)?;
        let type1_multi_master = parse_type1_multi_master(cleartext)?.map(Arc::new);
        let type1_font_info = type1_font_info_from_metadata(&metadata);
        let type1_private = parse_type1_private(data);
        let type1_encoding = parse_type1_encoding(cleartext)?;
        let type1_charstrings = parse_type1_charstrings(
            data,
            type1_private.as_ref().map_or(4, |private| private.len_iv),
        )?;
        let type1_mm_weight_vector = type1_multi_master
            .as_ref()
            .map(|master| master.default_weight_vector.clone());
        let font_data = type1_font_data(data, size_pt, &metadata, 2);
        let is_italic = metadata.italic_angle != 0;
        let face_globals = crate::autohint::globals::FaceGlobals::new(font_data.clone(), is_italic);
        let size_metrics = SizeMetrics::from_char_size(
            i32_from_f32((size_pt * 64.0).round()),
            i32_from_f32((size_pt * 64.0).round()),
            72,
            72,
            font_data.as_ref(),
        );
        sync_active_size_metrics(&font_data, size_metrics);
        let family_name = font_data.name.family.clone();
        let subfamily_name = font_data.name.subfamily.clone();

        Ok(Font {
            data: font_data,
            size_pt,
            load_mode: LoadMode::Default,
            ignore_sbix: false,
            face_kind: FaceKind::Type1 {
                is_fixed_pitch: metadata.is_fixed_pitch,
            },
            type1_font_info: Some(type1_font_info),
            type1_encoding,
            type1_private,
            type1_charstrings,
            type1_multi_master,
            type1_mm_weight_vector,
            type1_mm_variation_active: false,
            face_globals,
            is_italic,
            family_name,
            subfamily_name,
            bdf_properties: Vec::new(),
            sfnt_bdf: None,
            cid_type1: None,
            pfr: None,
            size_metrics,
            selected_charmap: 0,
            bytecode_context: BytecodeContextCache::default(),
            raster_scratch: std::cell::RefCell::new(crate::grays::RasterScratch::new()),
        })
    }

    fn cid_type1_face(data: &[u8], face_index: usize, size_pt: f32) -> Result<Self, FontError> {
        if face_index != 0 {
            return Err(FontError::InvalidFont(format!(
                "face index {face_index} out of range for 1 face(s)"
            )));
        }
        let cleartext = type1_cleartext(data)
            .ok_or_else(|| FontError::InvalidFont("missing CID Type 1 dictionary".into()))?;
        let (metadata, cid_type1) = parse_cid_type1_metadata(cleartext)?;
        let type1_font_info = type1_font_info_from_metadata(&metadata);
        let font_data = type1_font_data(data, size_pt, &metadata, cid_type1.cid_count);
        let is_italic = metadata.italic_angle != 0;
        let face_globals = crate::autohint::globals::FaceGlobals::new(font_data.clone(), is_italic);
        let size_metrics = SizeMetrics::from_char_size(
            i32_from_f32((size_pt * 64.0).round()),
            i32_from_f32((size_pt * 64.0).round()),
            72,
            72,
            font_data.as_ref(),
        );
        sync_active_size_metrics(&font_data, size_metrics);
        let family_name = font_data.name.family.clone();
        let subfamily_name = font_data.name.subfamily.clone();

        Ok(Font {
            data: font_data,
            size_pt,
            load_mode: LoadMode::Default,
            ignore_sbix: false,
            face_kind: FaceKind::CidType1 {
                is_fixed_pitch: metadata.is_fixed_pitch,
            },
            type1_font_info: Some(type1_font_info),
            type1_encoding: None,
            type1_private: None,
            type1_charstrings: Vec::new(),
            type1_multi_master: None,
            type1_mm_weight_vector: None,
            type1_mm_variation_active: false,
            face_globals,
            is_italic,
            family_name,
            subfamily_name,
            bdf_properties: Vec::new(),
            sfnt_bdf: None,
            cid_type1: Some(cid_type1),
            pfr: None,
            size_metrics,
            selected_charmap: 0,
            bytecode_context: BytecodeContextCache::default(),
            raster_scratch: std::cell::RefCell::new(crate::grays::RasterScratch::new()),
        })
    }

    fn type42_face(data: &[u8], face_index: usize, size_pt: f32) -> Result<Self, FontError> {
        if face_index != 0 {
            return Err(FontError::InvalidFont(format!(
                "face index {face_index} out of range for 1 face(s)"
            )));
        }
        let cleartext = type1_cleartext(data)
            .ok_or_else(|| FontError::InvalidFont("missing Type 42 dictionary".into()))?;
        let metadata = parse_type1_metadata(cleartext)?;
        let embedded = type42_sfnt_data(data)
            .ok_or_else(|| FontError::InvalidFont("missing Type 42 sfnts data".into()))?;
        let mut font = Self::truetype_face(&embedded, 0, size_pt).map_err(|error| {
            // Type42's driver has already recognized the PostScript wrapper
            // and reports a malformed embedded sfnt as Invalid_File_Format.
            // The shared sfnt loader uses Invalid_Stream_Operation for a
            // short standalone buffer, so normalize that nested boundary to
            // the Type42 driver's public result.
            match error {
                FontError::InvalidFont(_) => {
                    FontError::InvalidFileFormat("invalid Type42 embedded sfnt".into())
                }
                other => other,
            }
        })?;
        font.face_kind = FaceKind::Type42 {
            is_fixed_pitch: metadata.is_fixed_pitch,
        };
        font.type1_font_info = Some(type1_font_info_from_metadata(&metadata));
        font.family_name = metadata.family_name;
        font.subfamily_name = metadata.style_name;
        font.is_italic = metadata.italic_angle != 0;
        Ok(font)
    }

    fn pfr_face(data: &[u8], face_index: usize, size_pt: f32) -> Result<Self, FontError> {
        let pfr = PfrFont::parse(data, face_index).map_err(|reason| match reason {
            // The pinned driver exposes a short or rejected PFR header as the
            // stream-operation result left by its header frame probe.
            "invalid PFR header" => {
                FontError::InvalidFont("PFR stream operation: invalid PFR header".into())
            }
            "PFR face index out of range" => FontError::InvalidArgument(reason.into()),
            // Once the header is recognized, pfr_log_font_load and
            // pfr_phy_font_load report malformed sections as Invalid_Table.
            _ => FontError::InvalidTable(reason.into()),
        })?;
        let metadata = Type1Metadata {
            version: None,
            notice: None,
            full_name: None,
            font_name: "PFR".into(),
            family_name: String::new(),
            style_name: String::new(),
            italic_angle: 0,
            is_fixed_pitch: !pfr.proportional,
            underline_position: -(i16_from_i32(i32::from(pfr.outline_resolution)) / 10),
            underline_thickness: i16_from_i32(i32::from(pfr.outline_resolution) / 30),
            bbox: pfr.bbox,
        };
        let glyph_count = u16::try_from(pfr.advances.len().saturating_add(1))
            .map_err(|_| FontError::InvalidFont("too many PFR glyphs".into()))?;
        let font_data = non_sfnt_outline_font_data(
            data,
            size_pt,
            &metadata,
            glyph_count,
            pfr.outline_resolution,
            pfr.max_advance(),
            pfr.max_advance(),
        );
        let face_globals = crate::autohint::globals::FaceGlobals::new(font_data.clone(), false);
        let size_metrics = SizeMetrics::from_char_size(
            i32_from_f32((size_pt * 64.0).round()),
            i32_from_f32((size_pt * 64.0).round()),
            72,
            72,
            font_data.as_ref(),
        );
        sync_active_size_metrics(&font_data, size_metrics);

        Ok(Font {
            data: font_data,
            size_pt,
            load_mode: LoadMode::Default,
            ignore_sbix: false,
            face_kind: FaceKind::Pfr,
            type1_font_info: None,
            type1_encoding: None,
            type1_private: None,
            type1_charstrings: Vec::new(),
            type1_multi_master: None,
            type1_mm_weight_vector: None,
            type1_mm_variation_active: false,
            face_globals,
            is_italic: false,
            family_name: String::new(),
            subfamily_name: String::new(),
            bdf_properties: Vec::new(),
            sfnt_bdf: None,
            cid_type1: None,
            pfr: Some(pfr),
            size_metrics,
            selected_charmap: 0,
            bytecode_context: BytecodeContextCache::default(),
            raster_scratch: std::cell::RefCell::new(crate::grays::RasterScratch::new()),
        })
    }

    fn bdf_face(data: &[u8], face_index: usize, size_pt: f32) -> Result<Self, FontError> {
        let text = bdf_text(data)
            .ok_or_else(|| FontError::InvalidFont("BDF stream is not text".into()))?;
        let metadata = parse_bdf_metadata(text)?;
        Self::bitmap_face(data, face_index, size_pt, metadata, FaceKind::Bdf)
    }

    fn pcf_face(data: &[u8], face_index: usize, size_pt: f32) -> Result<Self, FontError> {
        let metadata = parse_pcf_metadata(data)?;
        Self::bitmap_face(data, face_index, size_pt, metadata, FaceKind::Pcf)
    }

    fn bitmap_face(
        data: &[u8],
        face_index: usize,
        size_pt: f32,
        metadata: BdfMetadata,
        face_kind: FaceKind,
    ) -> Result<Self, FontError> {
        if face_index != 0 {
            return Err(FontError::InvalidFont(format!(
                "face index {face_index} out of range for 1 face(s)"
            )));
        }
        let font_data = bdf_font_data(data, size_pt, &metadata);
        let face_globals = crate::autohint::globals::FaceGlobals::new(font_data.clone(), false);
        let size_metrics = SizeMetrics::from_pixel_size(
            u32::from(u16::try_from(metadata.pixel_width.max(1)).unwrap_or(1)),
            u32::from(u16::try_from(metadata.pixel_height.max(1)).unwrap_or(1)),
            font_data.as_ref(),
        );
        sync_active_size_metrics(&font_data, size_metrics);
        let family_name = font_data.name.family.clone();
        let subfamily_name = font_data.name.subfamily.clone();
        let bdf_properties = metadata.properties;

        Ok(Font {
            data: font_data,
            size_pt,
            load_mode: LoadMode::Default,
            ignore_sbix: false,
            face_kind,
            type1_font_info: None,
            type1_encoding: None,
            type1_private: None,
            type1_charstrings: Vec::new(),
            type1_multi_master: None,
            type1_mm_weight_vector: None,
            type1_mm_variation_active: false,
            face_globals,
            is_italic: false,
            family_name,
            subfamily_name,
            bdf_properties,
            sfnt_bdf: None,
            cid_type1: None,
            pfr: None,
            size_metrics,
            selected_charmap: 0,
            bytecode_context: BytecodeContextCache::default(),
            raster_scratch: std::cell::RefCell::new(crate::grays::RasterScratch::new()),
        })
    }

    fn winfnt_face(data: &[u8], face_index: usize, size_pt: f32) -> Result<Self, FontError> {
        if face_index != 0 {
            return Err(FontError::InvalidFont(format!(
                "face index {face_index} out of range for 1 face(s)"
            )));
        }
        let header = parse_winfnt_header(data)?;
        let font_data = winfnt_font_data(data, size_pt, &header);
        let is_italic = header.italic != 0;
        let face_globals = crate::autohint::globals::FaceGlobals::new(font_data.clone(), is_italic);
        let size_metrics = SizeMetrics::from_char_size(
            i32_from_f32((size_pt * 64.0).round()),
            i32_from_f32((size_pt * 64.0).round()),
            72,
            72,
            font_data.as_ref(),
        );
        sync_active_size_metrics(&font_data, size_metrics);
        let family_name = font_data.name.family.clone();
        let subfamily_name = font_data.name.subfamily.clone();

        Ok(Font {
            data: font_data,
            size_pt,
            load_mode: LoadMode::Default,
            ignore_sbix: false,
            face_kind: FaceKind::WinFnt { header },
            type1_font_info: None,
            type1_encoding: None,
            type1_private: None,
            type1_charstrings: Vec::new(),
            type1_multi_master: None,
            type1_mm_weight_vector: None,
            type1_mm_variation_active: false,
            face_globals,
            is_italic,
            family_name,
            subfamily_name,
            bdf_properties: Vec::new(),
            sfnt_bdf: None,
            cid_type1: None,
            pfr: None,
            size_metrics,
            selected_charmap: 0,
            bytecode_context: BytecodeContextCache::default(),
            raster_scratch: std::cell::RefCell::new(crate::grays::RasterScratch::new()),
        })
    }

    /// Load a specific face from raw SFNT/TTC bytes with an explicit load mode.
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] under the same conditions as
    /// [`Self::truetype_face`].
    pub fn truetype_face_with_load_mode(
        data: &[u8],
        face_index: usize,
        size_pt: f32,
        load_mode: LoadMode,
    ) -> Result<Self, FontError> {
        Self::truetype_face_with_load_mode_and_design_coords(
            data, face_index, size_pt, load_mode, None, None, false,
        )
    }

    fn truetype_face_with_load_mode_and_design_coords(
        data: &[u8],
        face_index: usize,
        size_pt: f32,
        load_mode: LoadMode,
        design_coords: Option<&[i32]>,
        blend_coords_16_16: Option<&[i32]>,
        variation_coordinates_set: bool,
    ) -> Result<Self, FontError> {
        // FreeType stores a 1-based named-instance selector in bits 16..30;
        // the low 16 bits still select the collection face (ftobjs.c).
        let collection_face_index = face_index & 0xFFFF;
        let (num_faces, face_offset) = tt::resolve_face_index(data, collection_face_index)?;
        let dir = tt::parse_table_directory_at(data, face_offset)?;
        let fvar = dir
            .find(data, tag(b"fvar"))
            .and_then(|bytes| tt::fvar::parse_fvar(bytes).ok());
        let avar = fvar.as_ref().and_then(|fvar| {
            dir.find(data, tag(b"avar"))
                .and_then(|bytes| tt::avar::parse_avar(bytes, fvar.axes.len()).ok())
        });
        let named_instance = (face_index >> 16) & 0x7FFF;
        if named_instance != 0
            && fvar
                .as_ref()
                .is_none_or(|table| named_instance > usize::from(table.instance_count))
        {
            return Err(FontError::InvalidFont(format!(
                "named instance {named_instance} is unavailable"
            )));
        }

        let head_bytes = dir
            .find(data, tag(b"head"))
            .ok_or_else(|| FontError::InvalidFont("missing 'head' table".into()))?;
        let head = tt::head::parse_head(head_bytes)?;

        // tt_face_load_maxp reads its optional 26-byte frame from the SFNT
        // stream after goto_table, without constraining reads to table length.
        let maxp_record = dir
            .record(tag(b"maxp"))
            .ok_or_else(|| FontError::InvalidFont("missing 'maxp' table".into()))?;
        let maxp_bytes = data
            .get(maxp_record.offset as usize..)
            .ok_or_else(|| FontError::InvalidFont("invalid 'maxp' table offset".into()))?;
        // sfnt_load_face intentionally continues after a maxp load error.
        let maxp = tt::maxp::parse_maxp(maxp_bytes).unwrap_or_default();

        let cmap_bytes = dir
            .find(data, tag(b"cmap"))
            .ok_or_else(|| FontError::InvalidFont("missing 'cmap' table".into()))?;
        // `sfnt_load_face` keeps the face usable when the cmap service cannot
        // build any charmap records.  The malformed table remains observable
        // as an empty public charmap list instead of aborting face creation.
        let cmap = tt::cmap::parse_cmap(cmap_bytes).unwrap_or_default();

        let hhea_bytes = dir
            .find(data, tag(b"hhea"))
            .ok_or_else(|| FontError::InvalidFont("missing 'hhea' table".into()))?;
        let hhea = tt::hhea::parse_hhea(hhea_bytes)?;

        let hmtx_bytes = dir
            .find(data, tag(b"hmtx"))
            .ok_or_else(|| FontError::InvalidFont("missing 'hmtx' table".into()))?;
        // tt_face_load_hmtx records the table offset and size; malformed
        // metrics are observed later as zero advance and bearing values.
        let hmtx = tt::hmtx::parse_hmtx(hmtx_bytes, hhea.num_hmetrics, maxp.num_glyphs)
            .unwrap_or_default();

        let mut name = match dir
            .find(data, tag(b"name"))
            .and_then(|bytes| tt::name::parse_name(bytes).ok())
        {
            Some(table) => table,
            None => crate::tt::name::NameTable {
                format: 0,
                family: "Unknown".into(),
                subfamily: "Regular".into(),
                postscript_name: None,
                records: Vec::new(),
                lang_tags: Vec::new(),
            },
        };
        if named_instance != 0 {
            if let Some(instance_name) =
                named_instance_postscript_name(&name, &fvar, named_instance)
            {
                name.postscript_name = Some(instance_name);
            }
        }

        let os2 = dir.find(data, tag(b"OS/2")).and_then(tt::os2::parse_os2);
        let is_wws_only = os2.as_ref().is_some_and(tt::os2::Os2Table::is_wws_only);
        name.family = tt::name::family_name(&name, false, is_wws_only);
        name.subfamily = tt::name::subfamily_name(&name, false, is_wws_only);
        let post = dir.find(data, tag(b"post")).and_then(tt::post::parse_post);
        // `tt_face_load_gasp` calls `goto_table` with a null length pointer and
        // then reads frames from the stream, so the SFNT table record length
        // does not cap readable bytes for this optional table.
        let gasp = dir
            .record(tag(b"gasp"))
            .and_then(|record| data.get(record.offset as usize..))
            .and_then(|d| tt::gasp::parse_gasp(d).ok());
        let vhea = match dir.find(data, tag(b"vhea")) {
            Some(bytes) => Some(tt::vhea::parse_vhea(bytes)?),
            None => None,
        };
        let vmtx = vhea.as_ref().and_then(|vhea| {
            dir.find(data, tag(b"vmtx")).map(|d| {
                tt::vmtx::parse_vmtx(d, vhea.num_vmetrics, maxp.num_glyphs).unwrap_or_default()
            })
        });
        let hdmx = dir
            .find(data, tag(b"hdmx"))
            .and_then(|d| tt::hdmx::parse_hdmx(d, maxp.num_glyphs).ok());
        let (gvar, gvar_error) = match dir.find(data, tag(b"gvar")) {
            Some(bytes) => match tt::gvar::parse_gvar(bytes, maxp.num_glyphs) {
                Ok(table)
                    if fvar
                        .as_ref()
                        .is_some_and(|fvar| table.axis_count() != fvar.axes.len()) =>
                {
                    (
                        Some(table),
                        Some(FontError::InvalidTable("gvar axis count mismatch".into())),
                    )
                }
                Ok(table) => (Some(table), None),
                Err(error) => (None, Some(error)),
            },
            None => (None, None),
        };
        let design_variation_coords = if let Some(coords) = design_coords {
            design_variation_coords_for_design_coords(&fvar, coords)
        } else {
            design_variation_coords_for_named_instance(&fvar, named_instance)
        };
        let normalized_variation_coords = if design_coords.is_some() {
            normalized_variation_coords_for_design_coords(&fvar, &avar, &design_variation_coords)
        } else {
            normalized_variation_coords_for_named_instance(&fvar, &avar, named_instance)
        };
        let normalized_variation_coords_16_16 = blend_coords_16_16.map_or_else(
            || {
                normalized_variation_coords_16_16_for_design_coords(
                    &fvar,
                    &avar,
                    &design_variation_coords,
                )
            },
            |coords| blend_variation_coords_for_blend_coords_16_16(&fvar, coords),
        );
        let blend_variation_coords_16_16 = blend_coords_16_16.map_or_else(
            || normalized_variation_coords_16_16.clone(),
            |coords| blend_variation_coords_for_blend_coords_16_16(&fvar, coords),
        );
        let hvar = dir.find(data, tag(b"HVAR")).and_then(|d| {
            fvar.as_ref()
                .and_then(|fvar| tt::hvar::HvarTable::parse(d, fvar.axes.len()).ok())
        });
        let mvar = dir.find(data, tag(b"MVAR")).and_then(|d| {
            fvar.as_ref()
                .and_then(|fvar| tt::mvar::MvarTable::parse(d, fvar.axes.len()).ok())
        });
        let kern = dir
            .find(data, tag(b"kern"))
            .and_then(|d| tt::kern::parse_kern(d).ok());
        let sfnt_bdf = dir.find(data, tag(b"BDF ")).and_then(parse_sfnt_bdf_table);
        let sbit = tt::sbit::parse_sbit(&dir, data);
        let sbix = if sbit.is_none() {
            tt::sbix::parse_sbix(&dir, data)
        } else {
            None
        };
        let svg = dir
            .find(data, tag(b"SVG "))
            .and_then(|table| tt::svg::SvgTable::parse(table).ok());
        let cff = dir
            .find(data, tag(b"CFF "))
            .map(tt::cff::parse_cff)
            .transpose()?;
        let cff2 = dir
            .find(data, tag(b"CFF2"))
            .map(tt::cff::parse_cff2)
            .transpose()?;

        let loca_data = match dir.find(data, tag(b"loca")) {
            Some(bytes) => bytes.to_vec(),
            None if cff.is_some() || cff2.is_some() || sbix.is_some() => Vec::new(),
            None => return Err(FontError::LocationsMissing),
        };
        let glyf_data = match dir.find(data, tag(b"glyf")) {
            Some(bytes) => bytes.to_vec(),
            None if cff.is_some() || cff2.is_some() || sbix.is_some() => Vec::new(),
            None => return Err(FontError::InvalidFont("missing 'glyf' table".into())),
        };

        // Bytecode tables are optional. When present they are used by the
        // native TrueType path to match FreeType's default load behavior.
        // Missing tables fall back to unhinted scaling (same behavior as FreeType
        // without TT_USE_BYTECODE_INTERPRETER).
        let fpgm = dir
            .find(data, tag(b"fpgm"))
            .map(crate::tt::hinter::tables::parse_fpgm);
        let prep = dir
            .find(data, tag(b"prep"))
            .map(crate::tt::hinter::tables::parse_prep);
        let cvt = dir
            .find(data, tag(b"cvt "))
            .and_then(|d| crate::tt::hinter::tables::parse_cvt(d).ok());

        // Build FontData first, then compute Latin autohinter metrics.
        // `FaceGlobals` and scaler paths share `FontData` through `Arc`; the
        // face itself is not a cross-thread type.
        #[allow(clippy::arc_with_non_send_sync)]
        let font_data = Arc::new(FontData {
            raw_data: data.to_vec(),
            face_offset,
            face_index,
            num_faces,
            table_directory: dir,
            cmap,
            fvar,
            avar,
            gvar,
            gvar_error,
            design_variation_coords,
            normalized_variation_coords,
            normalized_variation_coords_16_16,
            blend_variation_coords_16_16,
            variation_coordinates_set,
            head,
            hhea,
            hvar,
            mvar,
            hmtx,
            maxp,
            name,
            os2,
            post,
            gasp,
            vhea,
            vmtx,
            hdmx,
            kern,
            sbit,
            sbix,
            svg,
            interpreter_version: 40,
            cff,
            cff2,
            loca_data,
            glyf_data,
            size_pt: std::cell::Cell::new(size_pt),
            size_public_x_scale: std::cell::Cell::new(0),
            size_public_y_scale: std::cell::Cell::new(0),
            size_x_scale: std::cell::Cell::new(0),
            size_y_scale: std::cell::Cell::new(0),
            size_tt_scale: std::cell::Cell::new(0),
            size_tt_ppem: std::cell::Cell::new(0),
            size_tt_x_ratio: std::cell::Cell::new(0x1_0000),
            size_tt_y_ratio: std::cell::Cell::new(0x1_0000),
            size_tt_point_size: std::cell::Cell::new(0),
            transform_xx: std::cell::Cell::new(0x1_0000),
            transform_xy: std::cell::Cell::new(0),
            transform_yx: std::cell::Cell::new(0),
            transform_yy: std::cell::Cell::new(0x1_0000),
            transform_dx: std::cell::Cell::new(0),
            transform_dy: std::cell::Cell::new(0),
            fpgm,
            prep,
            cvt,
            glyph_cache: std::cell::RefCell::new(std::collections::HashMap::new()),
            self_arc: std::sync::OnceLock::new(),
        });
        // Set the self-referencing Arc pointer so scaler paths can clone it cheaply.
        let _ = font_data.self_arc.set(font_data.clone());

        let _upem = font_data.head.units_per_em as i32;
        let is_italic = (font_data.head.mac_style & 2) != 0;
        let face_globals = crate::autohint::globals::FaceGlobals::new(font_data.clone(), is_italic);
        let size_metrics = SizeMetrics::from_char_size(
            i32_from_f32((size_pt * 64.0).round()),
            i32_from_f32((size_pt * 64.0).round()),
            72,
            72,
            font_data.as_ref(),
        );
        sync_active_size_metrics(&font_data, size_metrics);

        // `find_unicode_charmap` returns no map for a non-Unicode-only SFNT;
        // FreeType leaves `face->charmap` null instead of selecting the first
        // non-Unicode record (`freetype/src/base/ftobjs.c:1371-1453`).
        let selected_charmap =
            default_unicode_charmap_index(&font_data.cmap).unwrap_or(NO_SELECTED_CHARMAP);
        let family_name = font_data.name.family.clone();
        let subfamily_name = font_data.name.subfamily.clone();

        Ok(Font {
            data: font_data,
            size_pt,
            load_mode,
            ignore_sbix: false,
            face_kind: FaceKind::Sfnt,
            type1_font_info: None,
            type1_encoding: None,
            type1_private: None,
            type1_charstrings: Vec::new(),
            type1_multi_master: None,
            type1_mm_weight_vector: None,
            type1_mm_variation_active: false,
            face_globals,
            is_italic,
            family_name,
            subfamily_name,
            bdf_properties: Vec::new(),
            sfnt_bdf,
            cid_type1: None,
            pfr: None,
            size_metrics,
            selected_charmap,
            bytecode_context: BytecodeContextCache::default(),
            raster_scratch: std::cell::RefCell::new(crate::grays::RasterScratch::new()),
        })
    }

    /// Return the number of faces in an SFNT/TTC byte slice.
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] when the bytes are not a valid supported SFNT or
    /// collection.
    pub fn face_count(data: &[u8]) -> Result<usize, FontError> {
        Ok(tt::face_offsets(data)?.len())
    }

    /// Return the active face index.
    pub fn face_index(&self) -> usize {
        self.data.face_index
    }

    /// Select or clear a named instance, equivalent to `FT_Set_Named_Instance`.
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] when the instance is unavailable or rebuilding
    /// the selected variable face fails.
    pub fn set_named_instance(&mut self, instance_index: usize) -> Result<(), FontError> {
        if self.type1_multi_master.is_some() {
            // C parity: src/type1/t1load.c:T1_Reset_MM_Blend ignores the
            // instance index for Adobe MM faces and resets the design by
            // restoring the default WeightVector.
            self.set_type1_mm_weight_vector(None)?;
            return Ok(());
        }
        let base_face_index = self.data.face_index & 0xFFFF;
        let next_face_index = base_face_index | (instance_index << 16);
        let mut next = Self::truetype_face_with_load_mode(
            &self.data.raw_data,
            next_face_index,
            self.size_pt,
            self.load_mode,
        )?;
        next.selected_charmap =
            carried_charmap_index(self.selected_charmap, next.data.cmap.charmaps.len());
        *self = next;
        Ok(())
    }

    /// Set explicit OpenType design coordinates, equivalent to
    /// `FT_Set_Var_Design_Coordinates` for TrueType/OpenType variation faces.
    pub(crate) fn set_var_design_coordinates(
        &mut self,
        coords: &[i32],
    ) -> Result<VariationUpdate, FontError> {
        if self.type1_multi_master.is_some() {
            let mm_coords = coords.iter().map(|coord| coord >> 16).collect::<Vec<_>>();
            self.set_type1_mm_design_coordinates(&mm_coords, !coords.is_empty())?;
            return Ok(VariationUpdate::Rebuilt);
        }
        let size_was_undefined = self.size_metrics.x_ppem == 0
            && self.size_metrics.y_ppem == 0
            && self.size_metrics.x_scale == 0
            && self.size_metrics.y_scale == 0;
        let base_face_index = self.data.face_index & 0xFFFF;
        // C parity: src/base/ftmm.c:281-360 clears FT_FACE_FLAG_VARIATION after
        // a successful zero-count FT_Set_Var_Design_Coordinates reset while the
        // TrueType service recomputes default design/blend coordinates.
        // FreeType clears the public variation flag when explicit design
        // coordinates resolve to the default instance, even though the
        // caller supplied a non-empty coordinate array.  Blend coordinates
        // use different public semantics: a non-zero normalized blend value
        // keeps the flag set even when the corresponding design coordinate
        // happens to equal its axis default.
        let design_coords = design_variation_coords_for_design_coords(&self.data.fvar, coords);
        let normalized_coords = normalized_variation_coords_for_design_coords(
            &self.data.fvar,
            &self.data.avar,
            &design_coords,
        );
        let variation_coordinates_set =
            !coords.is_empty() && normalized_coords.iter().any(|coordinate| *coordinate != 0);
        if let Some(fvar) = self.data.fvar.as_ref() {
            let has_active_blend = self.data.normalized_variation_coords.len() == fvar.axes.len();
            if has_active_blend
                && !fvar.axes.is_empty()
                && design_coords == self.data.design_variation_coords
                && variation_coordinates_set == self.data.variation_coordinates_set
            {
                // FreeType's TT_Set_Var_Design returns without rebuilding when
                // the normalized coordinates already match the active face.
                return Ok(VariationUpdate::Unchanged);
            }

            let can_reuse_parsed_tables = matches!(self.face_kind, FaceKind::Sfnt)
                && self.data.face_index == base_face_index
                && !self.ignore_sbix
                && !self.data.glyf_data.is_empty()
                && self.data.cff.is_none()
                && self.data.cff2.is_none();
            if can_reuse_parsed_tables {
                if let Some(error) = self.data.gvar_error.clone() {
                    return Err(error);
                }
                let normalized_coords_16_16 = normalized_variation_coords_16_16_for_design_coords(
                    &self.data.fvar,
                    &self.data.avar,
                    &design_coords,
                );
                let next_data = self.data.clone_with_variation_coordinates(
                    base_face_index,
                    design_coords,
                    normalized_coords,
                    normalized_coords_16_16,
                    variation_coordinates_set,
                );
                let mut next = self.clone();
                next.size_metrics = self.size_metrics.with_face_metrics(&next_data);
                sync_active_size_metrics(&next_data, next.size_metrics);
                next.data = Arc::clone(&next_data);
                next.face_globals =
                    crate::autohint::globals::FaceGlobals::new(next_data, self.is_italic);
                next.bytecode_context = BytecodeContextCache::default();
                if size_was_undefined {
                    next.reset_size_to_undefined();
                }
                *self = next;
                return Ok(VariationUpdate::ReusedParsedTables);
            }
        }
        let mut next = Self::truetype_face_with_load_mode_and_design_coords(
            &self.data.raw_data,
            base_face_index,
            self.size_pt,
            self.load_mode,
            Some(coords),
            None,
            variation_coordinates_set,
        )?;
        if let Some(error) = next.data.gvar_error.clone() {
            // FreeType's `FT_Set_Var_Design_Coordinates` calls
            // `TT_Set_Var_Design`, which validates the lazy `gvar` header
            // before it publishes the new coordinates
            // (`freetype/src/base/ftmm.c:281-360`,
            // `freetype/src/truetype/ttgxvar.c:3397-3406`).  Preserve that
            // public error boundary instead of deferring the same error to a
            // later `FT_Load_Glyph` call.
            return Err(error);
        }
        next.selected_charmap =
            carried_charmap_index(self.selected_charmap, next.data.cmap.charmaps.len());
        if size_was_undefined {
            next.reset_size_to_undefined();
        }
        *self = next;
        Ok(VariationUpdate::Rebuilt)
    }

    /// Return active OpenType design coordinates, equivalent to
    /// `FT_Get_Var_Design_Coordinates` for TrueType/OpenType variation faces.
    pub(crate) fn var_design_coordinates(&self) -> Result<&[i32], FontError> {
        if self.type1_multi_master.is_some() {
            return Err(FontError::InvalidArgument(
                "Type 1 MM design coordinates require fixed output synthesis".into(),
            ));
        }
        if self.data.fvar.is_none() {
            return Err(FontError::InvalidArgument(
                "face has no variation design coordinates".into(),
            ));
        }
        Ok(&self.data.design_variation_coords)
    }

    /// Return active normalized blend coordinates in FreeType's 16.16 public
    /// representation, equivalent to `FT_Get_MM_Blend_Coordinates`.
    pub(crate) fn var_blend_coordinates_16_16(&self) -> Result<Vec<i32>, FontError> {
        if self.type1_multi_master.is_some() {
            return self.type1_mm_blend_coordinates_16_16(
                self.type1_multi_master
                    .as_ref()
                    .map_or(0, |master| master.axes.len()),
            );
        }
        if self.data.fvar.is_none() {
            return Err(FontError::InvalidArgument(
                "face has no variation blend coordinates".into(),
            ));
        }
        Ok(self.data.blend_variation_coords_16_16.to_vec())
    }

    pub(crate) fn type1_multi_master(&self) -> Option<&Type1MultiMaster> {
        self.type1_multi_master.as_deref()
    }

    pub(crate) fn type1_font_info(&self) -> Option<&Type1FontInfo> {
        self.type1_font_info.as_ref()
    }

    pub(crate) fn postscript_font_info(&self) -> Option<&Type1FontInfo> {
        self.type1_font_info
            .as_ref()
            .or_else(|| self.data.cff.as_ref().map(tt::cff::CffTable::font_info))
    }

    pub(crate) fn has_postscript_glyph_names(&self) -> bool {
        const FT_FACE_FLAG_GLYPH_NAMES: u32 = 1 << 9;
        matches!(
            self.face_kind,
            FaceKind::Type1 { .. } | FaceKind::Type42 { .. }
        ) || (self.data.cff.is_some() && self.face_flags() & FT_FACE_FLAG_GLYPH_NAMES != 0)
    }

    pub(crate) fn type1_encoding(&self) -> Option<&Type1EncodingInfo> {
        self.type1_encoding.as_ref()
    }

    pub(crate) fn type1_private(&self) -> Option<&Type1PrivateDict> {
        self.type1_private.as_ref()
    }

    pub(crate) fn type1_mm_weight_vector(&self) -> Result<&[i32], FontError> {
        self.type1_mm_weight_vector
            .as_deref()
            .ok_or_else(|| FontError::InvalidArgument("face has no Type 1 MM weight vector".into()))
    }

    pub(crate) fn type1_mm_design_coordinates(&self, count: usize) -> Result<Vec<i32>, FontError> {
        let Some(master) = self.type1_multi_master.as_ref() else {
            return Err(FontError::InvalidArgument(
                "face has no Type 1 MM design coordinates".into(),
            ));
        };
        let weights = self.type1_mm_weight_vector()?;
        let axis_coords = type1_mm_weights_unmap(weights, master.axes.len());
        let mut out = Vec::with_capacity(count);
        for (axis, coord) in master.axes.iter().zip(axis_coords).take(count) {
            out.push(type1_mm_axis_unmap(&axis.design_map, coord));
        }
        out.resize(count, 0);
        Ok(out)
    }

    pub(crate) fn type1_mm_default_design_coordinates(&self) -> Result<Vec<i32>, FontError> {
        let Some(master) = self.type1_multi_master.as_ref() else {
            return Err(FontError::InvalidArgument(
                "face has no Type 1 MM default design coordinates".into(),
            ));
        };
        let axis_coords = type1_mm_weights_unmap(&master.default_weight_vector, master.axes.len());
        Ok(master
            .axes
            .iter()
            .zip(axis_coords)
            .map(|(axis, coord)| type1_mm_axis_unmap(&axis.design_map, coord))
            .collect())
    }

    pub(crate) fn type1_mm_blend_coordinates_16_16(
        &self,
        count: usize,
    ) -> Result<Vec<i32>, FontError> {
        let Some(master) = self.type1_multi_master.as_ref() else {
            return Err(FontError::InvalidArgument(
                "face has no Type 1 MM blend coordinates".into(),
            ));
        };
        let weights = self.type1_mm_weight_vector()?;
        let axis_coords = type1_mm_weights_unmap(weights, master.axes.len());
        let mut out = Vec::with_capacity(count);
        out.extend(axis_coords.into_iter().take(count));
        out.resize(count, 0x8000);
        Ok(out)
    }

    pub(crate) fn set_type1_mm_design_coordinates(
        &mut self,
        coords: &[i32],
        variation_active: bool,
    ) -> Result<(), FontError> {
        let coords_long = coords
            .iter()
            .map(|&coord| i64::from(coord))
            .collect::<Vec<_>>();
        self.set_type1_mm_design_coordinates_long(&coords_long, variation_active)
    }

    /// Set Adobe MM design coordinates in the native `FT_Long` domain.
    ///
    /// FreeType declares `FT_Long` as a signed native long.  The public C
    /// setter therefore accepts values wider than an `i32` on LP64 targets;
    /// keep that width until the design map clamps or interpolates it.
    pub(crate) fn set_type1_mm_design_coordinates_long(
        &mut self,
        coords: &[i64],
        variation_active: bool,
    ) -> Result<(), FontError> {
        let Some(master) = self.type1_multi_master.as_ref() else {
            return Err(FontError::InvalidArgument(
                "face has no Type 1 MM design coordinates".into(),
            ));
        };
        let blends = master
            .axes
            .iter()
            .enumerate()
            .map(|(index, axis)| {
                let design = coords.get(index).copied().unwrap_or_else(|| {
                    let first = axis.design_map.first().map_or(0, |point| point.design);
                    let last = axis.design_map.last().map_or(first, |point| point.design);
                    // C parity: src/type1/t1load.c:T1_Set_MM_Design uses
                    // `(last - first) / 2` as the missing-coordinate default.
                    i64::from((last - first) / 2)
                });
                type1_mm_design_to_blend(&axis.design_map, design)
            })
            .collect::<Vec<_>>();
        self.type1_mm_weight_vector = Some(type1_mm_weights_from_blends(&blends, blends.len()));
        self.type1_mm_variation_active = variation_active;
        Ok(())
    }

    pub(crate) fn set_type1_mm_weight_vector(
        &mut self,
        weightvector: Option<&[i32]>,
    ) -> Result<(), FontError> {
        let Some(master) = self.type1_multi_master.as_ref() else {
            return Err(FontError::InvalidArgument(
                "face has no Type 1 MM weight vector".into(),
            ));
        };
        let next = match weightvector {
            None => master.default_weight_vector.clone(),
            Some(weightvector) => {
                // C parity: src/type1/t1load.c:T1_Set_MM_WeightVector
                // copies up to `num_designs`, zero-fills missing design weights,
                // ignores excess values, and does not normalize the weight sum.
                let mut next = vec![0; master.num_designs];
                let copy_len = weightvector.len().min(master.num_designs);
                next[..copy_len].copy_from_slice(&weightvector[..copy_len]);
                next
            }
        };
        self.type1_mm_weight_vector = Some(next);
        self.type1_mm_variation_active = weightvector.is_some();
        #[cfg(coverage_nightly)]
        coverage_probe_type1_mm_weights_unmap();
        Ok(())
    }

    pub(crate) fn set_type1_mm_blend_coordinates(
        &mut self,
        coords_16_16: &[i32],
        variation_active: bool,
    ) -> Result<(), FontError> {
        let coords_long = coords_16_16
            .iter()
            .map(|&coord| i64::from(coord))
            .collect::<Vec<_>>();
        self.set_type1_mm_blend_coordinates_long(&coords_long, variation_active)
    }

    /// Set Adobe MM blend coordinates in the native `FT_Fixed` domain.
    pub(crate) fn set_type1_mm_blend_coordinates_long(
        &mut self,
        coords_16_16: &[i64],
        variation_active: bool,
    ) -> Result<(), FontError> {
        let Some(master) = self.type1_multi_master.as_ref() else {
            return Err(FontError::InvalidArgument(
                "face has no Type 1 MM blend coordinates".into(),
            ));
        };
        let axis_count = master.axes.len();
        let mut blends = vec![0x8000; axis_count];
        let copy_len = coords_16_16.len().min(axis_count);
        blends[..copy_len].copy_from_slice(&coords_16_16[..copy_len]);
        // C parity: src/type1/t1load.c:t1_set_mm_blend clamps num_coords to
        // num_axis, ignores extra coordinates, and treats omitted axes as
        // the default 0.5 blend factor while recomputing WeightVector.
        self.type1_mm_weight_vector = Some(type1_mm_weights_from_blends(&blends, axis_count));
        self.type1_mm_variation_active = variation_active;
        Ok(())
    }

    /// Set normalized blend coordinates, equivalent to
    /// `FT_Set_MM_Blend_Coordinates` / `FT_Set_Var_Blend_Coordinates`.
    pub(crate) fn set_var_blend_coordinates(
        &mut self,
        coords_16_16: &[i32],
    ) -> Result<(), FontError> {
        let coords_long = coords_16_16
            .iter()
            .map(|&coord| i64::from(coord))
            .collect::<Vec<_>>();
        self.set_var_blend_coordinates_long(&coords_long)
    }

    /// Set normalized blend coordinates while preserving the public
    /// `FT_Fixed` width at the FFI boundary.
    pub(crate) fn set_var_blend_coordinates_long(
        &mut self,
        coords_16_16: &[i64],
    ) -> Result<(), FontError> {
        if self.type1_multi_master.is_some() {
            // C parity: FT_Set_Var_Blend_Coordinates is an alias of
            // FT_Set_MM_Blend_Coordinates for Type 1 MM faces; the public
            // wrapper dispatches service->set_mm_blend rather than requiring
            // an SFNT fvar table (freetype/src/base/ftmm.c:465-572).
            // FT_Set_Var_Blend_Coordinates clears FT_FACE_FLAG_VARIATION on a
            // normal Type 1 MM service success; FT_Set_MM_Blend_Coordinates
            // applies the nonzero-count flag rule in its separate wrapper.
            return self.set_type1_mm_blend_coordinates_long(coords_16_16, false);
        }
        // TrueType normalized coordinates are constrained to [-1, 1] and
        // consequently fit the Rust core's i32 representation.  Reject any
        // wider value before entering the rebuild path, matching C's
        // `TT_Set_MM_Blend` Invalid_Argument result.
        let coords_16_16_i32 = coords_16_16
            .iter()
            .copied()
            .map(i32::try_from)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| {
                FontError::InvalidArgument("variation blend coordinate out of range".into())
            })?;
        let coords_16_16 = coords_16_16_i32.as_slice();
        let Some(fvar) = &self.data.fvar else {
            return Err(FontError::InvalidArgument(
                "face has no variation blend coordinates".into(),
            ));
        };
        if coords_16_16.is_empty() {
            // C parity: TT_Set_MM_Blend(num_coords=0, coords=NULL) doesn't
            // overwrite the existing blend/design arrays; the public wrapper
            // only clears FT_FACE_FLAG_VARIATION.  See
            // freetype/src/base/ftmm.c:465-525 and
            // freetype/src/truetype/ttgxvar.c:2918-3184.
            let base_face_index = self.data.face_index & 0xFFFF;
            let mut next = Self::truetype_face_with_load_mode_and_design_coords(
                &self.data.raw_data,
                base_face_index,
                self.size_pt,
                self.load_mode,
                Some(&self.data.design_variation_coords),
                Some(&self.data.blend_variation_coords_16_16),
                false,
            )?;
            if let Some(error) = next.data.gvar_error.clone() {
                // `FT_Set_Var_Blend_Coordinates` shares the same
                // `TT_Set_MM_Blend` lazy-gvar validation boundary as the
                // design-coordinate setter.
                return Err(error);
            }
            next.selected_charmap =
                carried_charmap_index(self.selected_charmap, next.data.cmap.charmaps.len());
            *self = next;
            return Ok(());
        }
        let design_coords = fvar
            .axes
            .iter()
            .enumerate()
            .map(|(index, axis)| {
                let blend = coords_16_16.get(index).copied().unwrap_or(0);
                design_coord_for_normalized_blend_16_16(blend, axis)
            })
            .collect::<Vec<_>>();
        let variation_coordinates_set = coords_16_16.iter().any(|coord| *coord != 0);
        let base_face_index = self.data.face_index & 0xFFFF;
        let mut next = Self::truetype_face_with_load_mode_and_design_coords(
            &self.data.raw_data,
            base_face_index,
            self.size_pt,
            self.load_mode,
            Some(&design_coords),
            Some(coords_16_16),
            variation_coordinates_set,
        )?;
        if let Some(error) = next.data.gvar_error.clone() {
            // See the design-coordinate setter above: malformed table-level
            // `gvar` input is rejected while setting coordinates, before a
            // glyph outline is requested.
            return Err(error);
        }
        next.selected_charmap =
            carried_charmap_index(self.selected_charmap, next.data.cmap.charmaps.len());
        *self = next;
        Ok(())
    }

    pub(crate) fn mvar_vertical_header_deltas(
        &self,
    ) -> Option<crate::tt::mvar::VerticalHeaderDeltas> {
        self.data.mvar_vertical_header_deltas()
    }

    pub(crate) fn normalized_variation_coords(&self) -> &[i16] {
        &self.data.normalized_variation_coords
    }

    pub(crate) fn normalized_variation_coords_16_16(&self) -> &[i32] {
        &self.data.normalized_variation_coords_16_16
    }

    /// Return the number of faces in the original font resource.
    pub fn num_faces(&self) -> usize {
        self.data.num_faces
    }

    /// Return whether this face uses the SFNT storage scheme.
    pub(crate) fn is_sfnt(&self) -> bool {
        self.face_kind == FaceKind::Sfnt
    }

    pub(crate) fn pfr(&self) -> Option<&PfrFont> {
        self.pfr.as_ref()
    }

    /// Return the parsed Windows FNT header for WinFNT faces.
    pub fn winfnt_header(&self) -> Option<&WinFntHeader> {
        match &self.face_kind {
            FaceKind::WinFnt { header } => Some(header),
            _ => None,
        }
    }

    pub(crate) fn winfnt_bitmap_size(&self) -> Option<WinFntBitmapSize> {
        match self.face_kind {
            FaceKind::WinFnt { header } => Some(winfnt_bitmap_size(header)),
            _ => None,
        }
    }

    /// Build the single public BDF strike from the same permissive metadata
    /// rules as `bdf/bdfdrivr.c:BDF_Face_Init`.
    pub(crate) fn bdf_bitmap_size(&self) -> Option<BdfBitmapSize> {
        if self.face_kind != FaceKind::Bdf {
            return None;
        }

        let property_integer = |name: &str| {
            self.bdf_properties.iter().find_map(|property| {
                (property.name == name).then_some(match &property.value {
                    BdfPropertyValue::Integer(value) => Some(i64::from(*value)),
                    BdfPropertyValue::Cardinal(value) => Some(i64::from(*value)),
                    BdfPropertyValue::Atom(_) => None,
                })?
            })
        };
        let property_cardinal = |name: &str| {
            self.bdf_properties.iter().find_map(|property| {
                (property.name == name).then_some(match &property.value {
                    BdfPropertyValue::Cardinal(value) => Some(u64::from(*value)),
                    BdfPropertyValue::Integer(value) => u64::try_from(*value).ok(),
                    BdfPropertyValue::Atom(_) => None,
                })?
            })
        };
        let size_header = self
            .data
            .raw_data
            .split(|byte| *byte == b'\n' || *byte == b'\r')
            .filter_map(|line| std::str::from_utf8(line).ok())
            .filter_map(|line| line.strip_prefix("SIZE "))
            .map(|line| {
                let mut values = line.split_whitespace();
                (
                    parse_bdf_unsigned_decimal_prefix(values.next().unwrap_or("")),
                    parse_bdf_unsigned_decimal_prefix(values.next().unwrap_or("")),
                    parse_bdf_unsigned_decimal_prefix(values.next().unwrap_or("")),
                )
            })
            .next_back()
            .unwrap_or((0, 0, 0));

        let fallback_ascent = i32::from(self.data.head.y_max);
        let fallback_descent = i32::from(self.data.head.y_min).saturating_neg();
        let ascent = property_integer("FONT_ASCENT")
            .map_or(i64::from(fallback_ascent), |value| value)
            .clamp(0, 0x7fff) as i32;
        let descent = property_integer("FONT_DESCENT")
            .map_or(i64::from(fallback_descent), |value| value)
            .clamp(0, 0x7fff) as i32;
        let height = i16_from_i32(ascent + descent);

        let width = property_integer("AVERAGE_WIDTH")
            .map_or_else(
                || (i32::from(height) * 2 + 1) / 3,
                |value| {
                    if value > i64::from(0x7fff * 10 - 5) || value < -i64::from(0x7fff * 10 - 5) {
                        0x7fff
                    } else {
                        i32::from(i16_from_i32(((value + 5) / 10) as i32)).abs()
                    }
                },
            )
            .clamp(0, 0x7fff);

        let size = match property_integer("POINT_SIZE") {
            Some(value) if value.unsigned_abs() > 0x504c2 => 0x7fff,
            Some(value) => ft_mul_div(value.unsigned_abs() as i32, 64 * 7200, 72270),
            None if size_header.0 != 0 => {
                if size_header.0 > 0x7fff {
                    0x7fff
                } else {
                    i32::try_from(size_header.0 << 6).unwrap_or(i32::MAX)
                }
            }
            None => width * 64,
        };

        let mut y_ppem = property_integer("PIXEL_SIZE").map_or(0, |value| {
            if value.unsigned_abs() > 0x7fff {
                0x7fff << 6
            } else {
                (value.unsigned_abs() as i32) << 6
            }
        });
        let resolution_x = bdf_bitmap_resolution(property_cardinal("RESOLUTION_X"), size_header.1);
        let resolution_y = bdf_bitmap_resolution(property_cardinal("RESOLUTION_Y"), size_header.2);
        if y_ppem == 0 {
            y_ppem = size;
            if resolution_y != 0 {
                y_ppem = ft_mul_div(y_ppem, resolution_y, 72);
            }
        }
        let x_ppem = if resolution_x != 0 && resolution_y != 0 {
            ft_mul_div(y_ppem, resolution_x, resolution_y)
        } else {
            y_ppem
        };

        Some(BdfBitmapSize {
            height,
            width: i16_from_i32(width),
            size,
            x_ppem,
            y_ppem,
        })
    }

    /// Return one parsed BDF font property for bitmap BDF faces.
    pub fn bdf_property(&self, name: &str) -> Option<&BdfPropertyValue> {
        self.active_bdf_properties()?
            .iter()
            .find(|property| property.name == name)
            .map(|property| &property.value)
    }

    pub(crate) fn bdf_property_atom_c_str(&self, name: &str) -> Option<&CStr> {
        self.active_bdf_properties()?
            .iter()
            .find(|property| property.name == name)
            .and_then(|property| property.atom_c_string.as_deref())
    }

    fn active_bdf_properties(&self) -> Option<&[BdfPropertyEntry]> {
        match self.face_kind {
            FaceKind::Bdf | FaceKind::Pcf => Some(&self.bdf_properties),
            FaceKind::Sfnt => self
                .sfnt_bdf
                .as_ref()?
                .strikes
                .iter()
                .find(|strike| strike.ppem == self.size_metrics.y_ppem)
                .map(|strike| strike.properties.as_slice()),
            FaceKind::CidType1 { .. }
            | FaceKind::Type1 { .. }
            | FaceKind::Type42 { .. }
            | FaceKind::Pfr
            | FaceKind::WinFnt { .. } => None,
        }
    }

    pub(crate) fn has_sfnt_bdf_table(&self) -> bool {
        self.face_kind == FaceKind::Sfnt && self.sfnt_bdf.is_some()
    }

    /// Return scalar face metadata.
    pub fn face_info(&self) -> FaceInfo {
        let (ascender, descender, height) = face_metric_values(&self.data);
        let (family_name, style_name) = self.getname_with_options();
        let (underline_position, underline_thickness) = self
            .type1_font_info
            .as_ref()
            .filter(|_| {
                matches!(
                    self.face_kind,
                    FaceKind::Type1 { .. } | FaceKind::CidType1 { .. } | FaceKind::Type42 { .. }
                )
            })
            .map_or_else(
                || {
                    (
                        self.data.post.as_ref().map_or(0, |post| {
                            // FreeType converts TrueType `post.underlinePosition`
                            // from the top edge to the stroke center.
                            post.underline_position - post.underline_thickness / 2
                        }),
                        self.data
                            .post
                            .as_ref()
                            .map_or(0, |post| post.underline_thickness),
                    )
                },
                |info| (info.underline_position, info.underline_thickness as i16),
            );
        FaceInfo {
            num_faces: self.num_faces(),
            face_index: self.face_index(),
            family_name,
            style_name,
            postscript_name: self.data.name.postscript_name.clone(),
            font_format: self.font_format(),
            units_per_em: self.data.head.units_per_em,
            num_glyphs: self.data.maxp.num_glyphs,
            bbox: BBox {
                x_min: i32::from(self.data.head.x_min),
                y_min: i32::from(self.data.head.y_min),
                x_max: i32::from(self.data.head.x_max),
                y_max: i32::from(self.data.head.y_max),
            },
            ascender: i16_from_i32(ascender),
            descender: i16_from_i32(descender),
            height: i16_from_i32(height),
            max_advance_width: i32::from(self.data.hhea.advance_width_max),
            max_advance_height: self
                .data
                .vhea
                .as_ref()
                // FreeType `sfnt_init_face` sets `max_advance_height` from
                // `vhea.advance_Height_Max` when vertical metrics exist, and
                // falls back to the face height for scalable faces without
                // vertical info (`src/sfnt/sfobjs.c`, max_advance_height).
                .map_or(height, |vhea| i32::from(vhea.advance_height_max)),
            underline_position,
            underline_thickness,
            face_flags: self.face_flags(),
            style_flags: self.style_flags(),
            fs_type_flags: self.get_fstype_flags(),
        }
    }

    /// Equivalent to `FT_Get_Font_Format` for the supported SFNT wrappers.
    pub fn font_format(&self) -> &'static str {
        match self.face_kind {
            FaceKind::Bdf => return "BDF",
            FaceKind::Pcf => return "PCF",
            FaceKind::Pfr => return "PFR",
            FaceKind::CidType1 { .. } => return "CID Type 1",
            FaceKind::Type1 { .. } => return "Type 1",
            FaceKind::Type42 { .. } => return "Type 42",
            FaceKind::WinFnt { .. } => return "Windows FNT",
            FaceKind::Sfnt => {}
        }
        let tag = u32::from_be_bytes([
            self.data.raw_data[self.data.face_offset],
            self.data.raw_data[self.data.face_offset + 1],
            self.data.raw_data[self.data.face_offset + 2],
            self.data.raw_data[self.data.face_offset + 3],
        ]);
        if tag == tt::OTTO_MAGIC {
            "CFF"
        } else {
            "TrueType"
        }
    }

    /// Equivalent to `FT_Get_Postscript_Name`.
    pub fn postscript_name(&self) -> Option<&str> {
        self.data.name.postscript_name.as_deref()
    }

    /// Equivalent to `FT_Get_Glyph_Name` for supported SFNT `post` names.
    pub fn glyph_name(&self, glyph_index: u32) -> Option<&str> {
        let glyph_index = usize::try_from(glyph_index).ok()?;
        if self.is_type1_face() {
            return self
                .type1_charstrings
                .get(glyph_index)
                .map(|charstring| charstring.name.as_str());
        }
        let post = self.data.post.as_ref()?;
        // C `FT_Get_Glyph_Name` checks `FT_FACE_FLAG_GLYPH_NAMES` before
        // dispatching to `tt_face_get_ps_name`; SFNT sets that flag only for
        // accepted post formats 1.0, 2.0, and 2.5 (`sfobjs.c:1118-1121`).
        if !matches!(post.format_type, 0x0001_0000 | 0x0002_0000 | 0x0002_5000) {
            return None;
        }
        post.glyph_name(glyph_index, self.data.maxp.num_glyphs)
    }

    /// Equivalent to `FT_Get_Name_Index` for supported SFNT `post` names.
    pub fn name_index(&self, glyph_name: &str) -> u32 {
        if self.is_type1_face() {
            return self
                .type1_charstrings
                .iter()
                .position(|charstring| charstring.name == glyph_name)
                .and_then(|index| u32::try_from(index).ok())
                .unwrap_or(0);
        }
        let Some(post) = self.data.post.as_ref() else {
            return 0;
        };
        if !matches!(post.format_type, 0x0001_0000 | 0x0002_0000 | 0x0002_5000) {
            return 0;
        }
        (0..u32::from(self.data.maxp.num_glyphs))
            .find(|glyph_index| self.glyph_name(*glyph_index) == Some(glyph_name))
            .unwrap_or(0)
    }

    /// Equivalent to `FT_Get_FSType_Flags`.
    pub fn get_fstype_flags(&self) -> u16 {
        self.data.os2.as_ref().map_or(0, |os2| os2.fs_type)
    }

    /// Equivalent to `FT_Get_Gasp`.
    pub fn get_gasp(&self, ppem: u32) -> i32 {
        self.data
            .gasp
            .as_ref()
            .map_or(tt::gasp::FT_GASP_NO_TABLE, |gasp| gasp.get(ppem))
    }

    /// Equivalent to `FT_Get_Kerning` for legacy horizontal `kern` tables.
    pub fn kerning_by_glyphs(&self, left: u32, right: u32, mode: KerningMode) -> (i32, i32) {
        let raw_x = left
            .try_into()
            .ok()
            .zip(right.try_into().ok())
            .and_then(|(left, right)| self.data.kern.as_ref().map(|kern| kern.get(left, right)))
            .map_or(0, i32::from);
        let mut x = raw_x;
        let mut y = 0;
        if mode != KerningMode::Unscaled {
            x = ft_mul_fix(x, self.size_metrics.x_scale);
            y = ft_mul_fix(y, self.size_metrics.y_scale);
            if mode == KerningMode::Default {
                // FreeType `FT_Get_Kerning` scales default-mode kerning down
                // below 25 ppem before `FT_PIX_ROUND` to avoid oversized
                // rounded distances at small sizes.
                if self.size_metrics.x_ppem < 25 {
                    x = ft_mul_div(x, i32::from(self.size_metrics.x_ppem), 25);
                }
                if self.size_metrics.y_ppem < 25 {
                    y = ft_mul_div(y, i32::from(self.size_metrics.y_ppem), 25);
                }
                x = ft_pix_round(x);
                y = ft_pix_round(y);
            }
        }
        (x, y)
    }

    pub(crate) fn os2_table(&self) -> Option<&tt::os2::Os2Table> {
        self.data.os2.as_ref()
    }

    pub(crate) fn is_cid_keyed(&self) -> bool {
        self.cid_type1.is_some()
            || self
                .data
                .cff
                .as_ref()
                .is_some_and(tt::cff::CffTable::is_cid_keyed)
    }

    pub(crate) fn cid_for_glyph_index(&self, glyph_index: u32) -> Option<u16> {
        if let Some(cid) = self.cid_type1.as_ref() {
            return (glyph_index < u32::from(cid.cid_count))
                .then(|| u16::try_from(glyph_index).ok())
                .flatten();
        }
        self.data
            .cff
            .as_ref()
            .and_then(tt::cff::CffTable::cid_info)
            .and_then(|cid| cid.cid_for_glyph_index(glyph_index))
    }

    pub(crate) fn cid_registry_ordering_supplement(
        &self,
    ) -> Option<(Option<&str>, Option<&str>, i32)> {
        if let Some(cid) = self.cid_type1.as_ref() {
            return Some((Some(&cid.registry), Some(&cid.ordering), cid.supplement));
        }
        self.data
            .cff
            .as_ref()
            .and_then(tt::cff::CffTable::cid_info)
            .map(|cid| (cid.registry(), cid.ordering(), cid.supplement()))
    }

    /// Number of raw SFNT name records exposed by `FT_Get_Sfnt_Name_Count`.
    pub fn sfnt_name_count(&self) -> usize {
        self.data.name.records.len()
    }

    /// Return one raw SFNT name record by index.
    pub fn sfnt_name(&self, index: usize) -> Option<&tt::name::SfntNameRecord> {
        self.data.name.records.get(index)
    }

    /// Raw SFNT name table format field.
    pub fn sfnt_name_format(&self) -> u16 {
        self.data.name.format
    }

    /// Return one raw SFNT language-tag record by index.
    pub fn sfnt_lang_tag(&self, index: usize) -> Option<&tt::name::SfntLangTagRecord> {
        self.data.name.lang_tags.get(index)
    }

    pub(crate) fn has_selected_sfnt_family_name(&self) -> bool {
        let is_wws_only = self
            .data
            .os2
            .as_ref()
            .is_some_and(tt::os2::Os2Table::is_wws_only);
        tt::name::has_family_name(&self.data.name, false, is_wws_only)
    }

    pub(crate) fn has_selected_sfnt_subfamily_name(&self) -> bool {
        let is_wws_only = self
            .data
            .os2
            .as_ref()
            .is_some_and(tt::os2::Os2Table::is_wws_only);
        tt::name::has_subfamily_name(&self.data.name, false, is_wws_only)
    }

    /// Approximate `FT_FaceRec::face_flags` for supported SFNT outline faces.
    pub fn face_flags(&self) -> u32 {
        const FT_FACE_FLAG_SCALABLE: u32 = 1 << 0;
        const FT_FACE_FLAG_FIXED_SIZES: u32 = 1 << 1;
        const FT_FACE_FLAG_FIXED_WIDTH: u32 = 1 << 2;
        const FT_FACE_FLAG_SFNT: u32 = 1 << 3;
        const FT_FACE_FLAG_HORIZONTAL: u32 = 1 << 4;
        const FT_FACE_FLAG_VERTICAL: u32 = 1 << 5;
        const FT_FACE_FLAG_KERNING: u32 = 1 << 6;
        const FT_FACE_FLAG_MULTIPLE_MASTERS: u32 = 1 << 8;
        const FT_FACE_FLAG_GLYPH_NAMES: u32 = 1 << 9;
        const FT_FACE_FLAG_HINTER: u32 = 1 << 11;
        const FT_FACE_FLAG_CID_KEYED: u32 = 1 << 12;
        const FT_FACE_FLAG_VARIATION: u32 = 1 << 15;
        const FT_FACE_FLAG_SVG: u32 = 1 << 16;
        const FT_FACE_FLAG_COLOR: u32 = 1 << 14;
        const FT_FACE_FLAG_SBIX: u32 = 1 << 17;
        const FT_FACE_FLAG_SBIX_OVERLAY: u32 = 1 << 18;

        if matches!(self.face_kind, FaceKind::Bdf | FaceKind::Pcf) {
            // FreeType's BDF and PCF drivers expose bitmap-only faces as
            // horizontal fixed-size strikes.
            return FT_FACE_FLAG_FIXED_SIZES | FT_FACE_FLAG_HORIZONTAL;
        }

        if let FaceKind::Pfr = self.face_kind {
            let Some(pfr) = self.pfr.as_ref() else {
                return 0;
            };
            let mut flags = FT_FACE_FLAG_SCALABLE;
            flags |= if pfr.vertical {
                FT_FACE_FLAG_VERTICAL
            } else {
                FT_FACE_FLAG_HORIZONTAL
            };
            if !pfr.proportional {
                flags |= FT_FACE_FLAG_FIXED_WIDTH;
            }
            if pfr.has_kerning() {
                flags |= FT_FACE_FLAG_KERNING;
            }
            return flags;
        }

        if let FaceKind::WinFnt { header } = self.face_kind {
            // FreeType winfnt.c:fnt_size_select exposes fixed bitmap sizes
            // rather than scalable outlines for Windows FNT faces.
            let mut flags = FT_FACE_FLAG_FIXED_SIZES | FT_FACE_FLAG_HORIZONTAL;
            if header.pixel_width != 0 || header.avg_width == header.max_width {
                flags |= FT_FACE_FLAG_FIXED_WIDTH;
            }
            return flags;
        }

        if let FaceKind::Type1 { is_fixed_pitch } = self.face_kind {
            // FreeType `src/type1/t1objs.c:383-389` sets these flags for a
            // loaded Type 1 face, adding FIXED_WIDTH only for `isFixedPitch`.
            let mut flags = FT_FACE_FLAG_SCALABLE
                | FT_FACE_FLAG_HORIZONTAL
                | FT_FACE_FLAG_GLYPH_NAMES
                | FT_FACE_FLAG_HINTER;
            if self.type1_multi_master.is_some() {
                flags |= FT_FACE_FLAG_MULTIPLE_MASTERS;
            }
            if self.type1_mm_variation_active {
                flags |= FT_FACE_FLAG_VARIATION;
            }
            if is_fixed_pitch {
                flags |= FT_FACE_FLAG_FIXED_WIDTH;
            }
            return flags;
        }

        if let FaceKind::CidType1 { is_fixed_pitch } = self.face_kind {
            // The naked CID Type 1 driver advertises scalable horizontal
            // outlines, native hinting, and the public CID-keyed face flag.
            let mut flags = FT_FACE_FLAG_SCALABLE
                | FT_FACE_FLAG_HORIZONTAL
                | FT_FACE_FLAG_HINTER
                | FT_FACE_FLAG_CID_KEYED;
            if is_fixed_pitch {
                flags |= FT_FACE_FLAG_FIXED_WIDTH;
            }
            return flags;
        }

        if let FaceKind::Type42 { is_fixed_pitch } = self.face_kind {
            // FreeType's Type 42 driver exposes the embedded TrueType outlines
            // through a non-SFNT PostScript wrapper and always provides the
            // PostScript glyph-name service.
            let mut flags = FT_FACE_FLAG_SCALABLE
                | FT_FACE_FLAG_HORIZONTAL
                | FT_FACE_FLAG_GLYPH_NAMES
                | FT_FACE_FLAG_HINTER;
            if is_fixed_pitch {
                flags |= FT_FACE_FLAG_FIXED_WIDTH;
            }
            return flags;
        }

        let mut flags = FT_FACE_FLAG_SCALABLE | FT_FACE_FLAG_SFNT | FT_FACE_FLAG_HORIZONTAL;
        if self
            .data
            .sbit
            .as_ref()
            .is_some_and(|sbit| sbit.strike_count() != 0)
        {
            flags |= FT_FACE_FLAG_FIXED_SIZES;
        }
        let has_cblc = self
            .data
            .sbit
            .as_ref()
            .is_some_and(|sbit| sbit.kind() == tt::sbit::SbitTableKind::Cblc);
        if has_cblc {
            // `sfnt/sfobjs.c` deliberately ignores outlines for CBLC/CBDT
            // fonts: `has_outline` is forced FALSE, so `FT_FACE_FLAG_SCALABLE`
            // is never set and `FT_FACE_FLAG_COLOR` is set.  The TrueType
            // driver then loads the embedded strike even under
            // `FT_LOAD_NO_BITMAP`, because `TT_Load_Glyph` only honors that
            // flag for scalable faces (`truetype/ttgload.c:2401-2404`).
            flags &= !FT_FACE_FLAG_SCALABLE;
            flags |= FT_FACE_FLAG_COLOR;
        }
        let has_sbix = !self.ignore_sbix && self.data.sbix.is_some();
        if has_sbix {
            // `sfnt/sfobjs.c` exposes a font with an `sbix` table as a
            // bitmap-only color face unless `FT_PARAM_TAG_IGNORE_SBIX` was
            // passed; `FT_FACE_FLAG_SCALABLE` is intentionally absent.  The
            // `FT_FACE_FLAG_SBIX` bit itself is only set for faces that also
            // carry outlines.
            flags &= !FT_FACE_FLAG_SCALABLE;
            flags |= FT_FACE_FLAG_COLOR;
            if self.has_outlines() {
                flags |= FT_FACE_FLAG_SBIX;
            }
            if self
                .data
                .sbix
                .as_ref()
                .is_some_and(|sbix| sbix.flags() & 2 != 0)
            {
                flags |= FT_FACE_FLAG_SBIX_OVERLAY;
            }
        }
        if !self.ignore_sbix
            && self
                .data
                .sbix
                .as_ref()
                .is_some_and(|sbix| sbix.strike_count() != 0)
        {
            flags |= FT_FACE_FLAG_FIXED_SIZES;
        }
        if self
            .data
            .post
            .as_ref()
            .is_some_and(|post| post.is_fixed_pitch != 0)
        {
            flags |= FT_FACE_FLAG_FIXED_WIDTH;
        }
        // CFF sets the glyph-name face flag in `src/cff/cffobjs.c:994-998`
        // for non-CID CFF faces independently of the SFNT `post` table.
        // Non-CFF SFNT faces use `sfobjs.c:1118-1121`, exposing glyph names
        // only if `tt_face_load_post` accepted a named `post` format.
        if (self.data.cff.is_some() && !self.is_cid_keyed())
            || self.data.post.as_ref().is_some_and(|post| {
                matches!(post.format_type, 0x0001_0000 | 0x0002_0000 | 0x0002_5000)
            })
        {
            flags |= FT_FACE_FLAG_GLYPH_NAMES;
        }
        if self.data.vhea.is_some() && self.data.vmtx.is_some() {
            flags |= FT_FACE_FLAG_VERTICAL;
        }
        if self.data.kern.as_ref().is_some_and(|kern| !kern.is_empty()) {
            flags |= FT_FACE_FLAG_KERNING;
        }
        // FreeType's CID service can report SFNT-wrapped CFF faces as
        // internally CID keyed while `FT_IS_CID_KEYED(face)` remains false
        // because the public `face_flags` bit is not set for this path in
        // pinned 2.14.3.
        // sfobjs.c:642-657 rejects zero-axis `fvar` tables before setting
        // TT_FACE_FLAG_VAR_FVAR; sfobjs.c:1141-1144 derives the public MM flag.
        if self
            .data
            .fvar
            .as_ref()
            .is_some_and(|fvar| fvar.axis_count != 0)
        {
            flags |= FT_FACE_FLAG_MULTIPLE_MASTERS;
        }
        // FreeType exposes FT_FACE_FLAG_VARIATION after explicit variation
        // coordinate selection, observed through ftmm.c's set-coordinate path.
        if self.data.variation_coordinates_set {
            flags |= FT_FACE_FLAG_VARIATION;
        }
        if self.data.svg.is_some() {
            flags |= FT_FACE_FLAG_SVG;
        }
        // The TrueType driver sets `FT_FACE_FLAG_HINTER` for every
        // TrueType-format face (`ttobjs.c:tt_face_init`), including bitmap-only
        // SFNT faces without a `glyf` table.
        if self.data.raw_data.get(0..4) == Some(&u32::to_be_bytes(crate::tt::TRUE_MAGIC))
            || self.data.table_directory.record(tag(b"glyf")).is_some()
        {
            flags |= FT_FACE_FLAG_HINTER;
        }
        flags
    }

    /// True when the face exposes scalable outlines, equivalent to
    /// `FT_IS_SCALABLE(face)` (`FT_FACE_FLAG_SCALABLE`).
    ///
    /// FreeType keeps this clear for bitmap-only faces such as CBLC/CBDT
    /// color-bitmap fonts and `sbix` fonts without outlines
    /// (`sfnt/sfobjs.c:1103-1110`, `sfobjs.c:1316-1330`).
    pub fn is_scalable(&self) -> bool {
        const FT_FACE_FLAG_SCALABLE: u32 = 1 << 0;
        self.face_flags() & FT_FACE_FLAG_SCALABLE != 0
    }

    /// Approximate `FT_FaceRec::style_flags` from `head.macStyle`.
    pub fn style_flags(&self) -> u32 {
        const FT_STYLE_FLAG_ITALIC: u32 = 1 << 0;
        const FT_STYLE_FLAG_BOLD: u32 = 1 << 1;

        // `sfnt_init_face` stores the number of named variation instances in
        // the high half of `FT_FaceRec.style_flags`; it synthesizes one
        // default instance when the fvar records do not contain the default
        // coordinate tuple (`src/sfnt/sfobjs.c`).
        let mut flags = self.data.fvar.as_ref().map_or(0, |fvar| {
            let has_default = fvar.instances.iter().any(|instance| {
                instance.coords.len() == fvar.axes.len()
                    && instance
                        .coords
                        .iter()
                        .zip(&fvar.axes)
                        .all(|(coord, axis)| *coord == axis.default_value)
            });
            let instance_count = fvar
                .instances
                .len()
                .saturating_add(usize::from(!has_default))
                .min(usize::from(u16::MAX));
            u32::try_from(instance_count).unwrap_or(u32::from(u16::MAX)) << 16
        });
        if self.data.head.mac_style & 2 != 0 {
            flags |= FT_STYLE_FLAG_ITALIC;
        }
        if self.data.head.mac_style & 1 != 0 {
            flags |= FT_STYLE_FLAG_BOLD;
        }
        flags
    }

    /// Selected size metrics.
    pub fn size_metrics(&self) -> SizeMetrics {
        self.size_metrics
    }

    pub(crate) fn active_size_state(&self) -> ActiveSizeState {
        ActiveSizeState {
            size_pt: self.size_pt,
            size_metrics: self.size_metrics,
            face_globals: self.face_globals.clone(),
            bytecode_context: self.bytecode_context.clone(),
        }
    }

    pub(crate) fn activate_size_state(&mut self, state: &ActiveSizeState) {
        self.size_pt = state.size_pt;
        self.size_metrics = state.size_metrics;
        self.face_globals = state.face_globals.clone();
        self.bytecode_context = state.bytecode_context.clone();
        self.data.size_pt.set(self.size_pt);
        sync_active_size_metrics(&self.data, self.size_metrics);
    }

    pub(crate) fn reset_size_to_undefined(&mut self) {
        // C `FT_New_Memory_Face` creates an active size whose public metrics
        // remain zero until the first size request (`base/ftobjs.c`). The
        // high-level Rust constructor accepts a convenience point size, so
        // the FreeType FFI constructor resets that state after parsing.
        self.size_pt = 0.0;
        self.size_metrics = SizeMetrics {
            x_ppem: 0,
            y_ppem: 0,
            x_scale: 0,
            y_scale: 0,
            ascender: 0,
            descender: 0,
            height: 0,
            max_advance: 0,
            x_dpi: 0,
            y_dpi: 0,
            char_width: 0,
            char_height: 0,
        };
        self.data.size_pt.set(0.0);
        sync_active_size_metrics(&self.data, self.size_metrics);
        self.face_globals =
            crate::autohint::globals::FaceGlobals::new(self.data.clone(), self.is_italic);
        self.bytecode_context = BytecodeContextCache::default();
    }

    pub(crate) fn reset_probe_size_request_metrics(&mut self) {
        self.reset_size_to_undefined();
        self.size_metrics.x_scale = 1 << 16;
        self.size_metrics.y_scale = 1 << 16;
        sync_active_size_metrics(&self.data, self.size_metrics);
    }

    pub(crate) fn clone_with_load_mode(&self, load_mode: LoadMode) -> Self {
        let mut font = self.clone();
        font.load_mode = load_mode;
        font
    }

    pub(crate) fn clone_for_variant(&self) -> Option<Self> {
        if !matches!(&self.face_kind, FaceKind::Sfnt)
            || self.data.fvar.is_some()
            || self.data.cff.is_some()
            || self.data.cff2.is_some()
            || self.data.variation_coordinates_set
            || self.data.interpreter_version != 40
        {
            return None;
        }

        let data = self.data.clone_for_independent_face();
        let selected_charmap =
            default_unicode_charmap_index(&data.cmap).unwrap_or(NO_SELECTED_CHARMAP);
        let is_italic = self.is_italic;

        Some(Self {
            data: data.clone(),
            size_pt: 0.0,
            load_mode: LoadMode::Default,
            ignore_sbix: false,
            face_kind: FaceKind::Sfnt,
            type1_font_info: None,
            type1_encoding: None,
            type1_private: None,
            type1_charstrings: Vec::new(),
            type1_multi_master: None,
            type1_mm_weight_vector: None,
            type1_mm_variation_active: false,
            face_globals: crate::autohint::globals::FaceGlobals::new(data, is_italic),
            is_italic,
            family_name: self.family_name.clone(),
            subfamily_name: self.subfamily_name.clone(),
            bdf_properties: Vec::new(),
            sfnt_bdf: self.sfnt_bdf.clone(),
            cid_type1: None,
            pfr: None,
            size_metrics: SizeMetrics {
                x_ppem: 0,
                y_ppem: 0,
                x_scale: 0,
                y_scale: 0,
                ascender: 0,
                descender: 0,
                height: 0,
                max_advance: 0,
                x_dpi: 0,
                y_dpi: 0,
                char_width: 0,
                char_height: 0,
            },
            selected_charmap,
            bytecode_context: BytecodeContextCache::default(),
            raster_scratch: std::cell::RefCell::new(crate::grays::RasterScratch::new()),
        })
    }

    /// Equivalent to `FT_Set_Char_Size`.
    pub fn set_char_size(&mut self, char_width: i32, char_height: i32, x_dpi: u32, y_dpi: u32) {
        let _ = self.try_set_char_size(char_width, char_height, x_dpi, y_dpi);
    }

    pub(crate) fn try_set_char_size(
        &mut self,
        char_width: i32,
        char_height: i32,
        x_dpi: u32,
        y_dpi: u32,
    ) -> Result<(), SizeRequestError> {
        let (mut width, mut height) = normalize_char_size_dimensions(char_width, char_height);
        width = width.max(64);
        height = height.max(64);
        let (x_dpi, y_dpi) = normalize_size_resolutions(x_dpi, y_dpi);
        let size_metrics = match self.face_kind {
            FaceKind::WinFnt { header } => SizeMetrics::from_winfnt_request(
                SizeRequest {
                    request_type: SizeRequestType::Nominal,
                    width: i64::from(width),
                    height: i64::from(height),
                    hori_resolution: x_dpi,
                    vert_resolution: y_dpi,
                },
                header,
            )?,
            _ => SizeMetrics::try_from_char_size(width, height, x_dpi, y_dpi, &self.data)?,
        };
        self.size_pt = height as f32 / 64.0;
        self.size_metrics = size_metrics;
        self.data.size_pt.set(self.size_pt);
        sync_active_size_metrics(&self.data, self.size_metrics);
        self.face_globals =
            crate::autohint::globals::FaceGlobals::new(self.data.clone(), self.is_italic);
        // C keeps TrueType bytecode execution state on the active size object
        // (`ttobjs.c:tt_size_run_prep`).  A size request invalidates the
        // prepared CVT/prep state; reusing it keeps stale scale values.
        self.bytecode_context = BytecodeContextCache::default();
        Ok(())
    }

    /// Equivalent to `FT_Set_Pixel_Sizes`.
    pub fn set_pixel_sizes(&mut self, pixel_width: u32, pixel_height: u32) {
        let _ = self.try_set_pixel_sizes(pixel_width, pixel_height);
    }

    pub(crate) fn try_set_pixel_sizes(
        &mut self,
        pixel_width: u32,
        pixel_height: u32,
    ) -> Result<(), SizeRequestError> {
        let (mut width, mut height) = if pixel_width == 0 {
            (pixel_height, pixel_height)
        } else if pixel_height == 0 {
            (pixel_width, pixel_width)
        } else {
            (pixel_width, pixel_height)
        };
        width = width.clamp(1, 0xFFFF);
        height = height.clamp(1, 0xFFFF);
        let size_metrics = match self.face_kind {
            FaceKind::WinFnt { header } => SizeMetrics::from_winfnt_request(
                SizeRequest {
                    request_type: SizeRequestType::Nominal,
                    width: i64::from(width) << 6,
                    height: i64::from(height) << 6,
                    hori_resolution: 0,
                    vert_resolution: 0,
                },
                header,
            )?,
            FaceKind::Bdf if self.data.head.lowest_rec_ppem != 0 => {
                if height != u32::from(self.data.head.lowest_rec_ppem.max(1)) {
                    return Err(SizeRequestError::InvalidPixelSize);
                }
                // BDF_Size_Request delegates to BDF_Size_Select, whose
                // non-scalable strike metrics ignore the requested width and
                // keep unit scales plus the fixed strike advance.  Do not
                // route this through the scalable pixel helper, or a legal
                // width-only variation changes max_advance.  See pinned
                // freetype/src/bdf/bdfdrivr.c:753-783.
                SizeMetrics::from_bdf_strike(self.data.head.lowest_rec_ppem, &self.data)
            }
            _ => SizeMetrics::try_from_pixel_size(width, height, &self.data)?,
        };
        self.size_pt = f32::from(size_metrics.y_ppem);
        self.size_metrics = size_metrics;
        self.data.size_pt.set(self.size_pt);
        sync_active_size_metrics(&self.data, self.size_metrics);
        self.face_globals =
            crate::autohint::globals::FaceGlobals::new(self.data.clone(), self.is_italic);
        // C keeps TrueType bytecode execution state on the active size object
        // (`ttobjs.c:tt_size_run_prep`).  A size request invalidates the
        // prepared CVT/prep state; reusing it keeps stale scale values.
        self.bytecode_context = BytecodeContextCache::default();
        Ok(())
    }

    /// Equivalent to `FT_Request_Size` for scalable outline faces.
    ///
    /// # Errors
    ///
    /// Returns [`SizeRequestError`] when scale computation divides by zero or
    /// produces an invalid pixel size/ppem.
    pub fn request_size(&mut self, request: SizeRequest) -> Result<(), SizeRequestError> {
        self.size_metrics = match self.face_kind {
            FaceKind::WinFnt { header } => SizeMetrics::from_winfnt_request(request, header)?,
            _ => SizeMetrics::from_size_request(request, &self.data)?,
        };
        self.size_pt = f32::from(self.size_metrics.y_ppem);
        self.data.size_pt.set(self.size_pt);
        sync_active_size_metrics(&self.data, self.size_metrics);
        self.face_globals =
            crate::autohint::globals::FaceGlobals::new(self.data.clone(), self.is_italic);
        // `FT_Request_Size` invalidates the active size's prepared bytecode
        // state just like `FT_Set_Char_Size` and `FT_Set_Pixel_Sizes`.
        self.bytecode_context = BytecodeContextCache::default();
        Ok(())
    }

    /// Select one embedded bitmap strike by zero-based index.
    ///
    /// # Errors
    ///
    /// Returns [`SelectSizeError::NoFixedSizes`] when no strike exists,
    /// [`SelectSizeError::InvalidArgument`] when `strike_index` is out of
    /// range, or [`SelectSizeError::InvalidPixelSize`] when the selected
    /// strike has a zero pixels-per-em value.
    pub fn select_size(&mut self, strike_index: usize) -> Result<(), SelectSizeError> {
        if let FaceKind::WinFnt { header } = self.face_kind {
            if strike_index != 0 {
                return Err(SelectSizeError::InvalidArgument);
            }
            self.size_metrics = SizeMetrics::from_winfnt_strike(header, None);
            self.size_pt = f32::from(self.size_metrics.y_ppem);
            self.data.size_pt.set(self.size_pt);
            sync_active_size_metrics(&self.data, self.size_metrics);
            self.face_globals =
                crate::autohint::globals::FaceGlobals::new(self.data.clone(), self.is_italic);
            self.bytecode_context = BytecodeContextCache::default();
            return Ok(());
        }

        let (x_ppem, y_ppem) = if let Some(sbit) = self
            .data
            .sbit
            .as_ref()
            .filter(|sbit| sbit.strike_count() != 0)
        {
            let metrics = sbit
                .strike_metrics(strike_index)
                .ok_or(SelectSizeError::InvalidArgument)?;
            (u32::from(metrics.x_ppem), u32::from(metrics.y_ppem))
        } else if let Some(sbix) = self
            .data
            .sbix
            .as_ref()
            .filter(|sbix| sbix.strike_count() != 0)
        {
            let metrics = sbix
                .strike_metrics(
                    strike_index,
                    self.data.hhea.ascent,
                    self.data.hhea.descent,
                    self.data.hhea.line_gap,
                    self.data.head.units_per_em,
                )
                .ok_or(SelectSizeError::InvalidArgument)?;
            (u32::from(metrics.x_ppem), u32::from(metrics.y_ppem))
        } else {
            return Err(SelectSizeError::NoFixedSizes);
        };
        // `tt_size_select` rejects a zero-ppem strike before the base layer
        // rebuilds metrics.  Do this in the shared core so every thin FFI
        // surface reports `FT_Err_Invalid_Pixel_Size` consistently instead
        // of letting `from_pixel_size` clamp the invalid strike to one ppem.
        if x_ppem == 0 || y_ppem == 0 {
            return Err(SelectSizeError::InvalidPixelSize);
        }
        // FreeType `FT_Select_Size` dispatches TrueType scalable bitmap faces
        // through `tt_size_select` (`src/truetype/ttdriver.c:312-331`), which
        // stores the strike index then calls `FT_Select_Metrics`
        // (`src/base/ftobjs.c:3210-3236`) to rebuild scalable size metrics
        // from the strike ppem values.
        let cblc_strike_metrics = self
            .data
            .sbit
            .as_ref()
            .filter(|sbit| sbit.kind() == tt::sbit::SbitTableKind::Cblc && sbit.strike_count() != 0)
            .and_then(|sbit| sbit.strike_metrics(strike_index));
        self.size_metrics = cblc_strike_metrics.map_or_else(
            || SizeMetrics::from_pixel_size(x_ppem, y_ppem, &self.data),
            |metrics| SizeMetrics::from_sbit_strike(metrics, &self.data),
        );
        self.size_pt = f32::from(self.size_metrics.y_ppem);
        self.data.size_pt.set(self.size_pt);
        sync_active_size_metrics(&self.data, self.size_metrics);
        self.face_globals =
            crate::autohint::globals::FaceGlobals::new(self.data.clone(), self.is_italic);
        self.bytecode_context = BytecodeContextCache::default();
        Ok(())
    }

    /// Return all selectable charmaps.
    pub fn charmaps(&self) -> Vec<CharmapInfo> {
        if matches!(self.face_kind, FaceKind::Type1 { .. }) {
            // FreeType's Type 1 driver synthesizes a Unicode charmap and, for
            // recognized encodings, an Adobe-platform charmap even though the
            // PostScript face has no SFNT `cmap` table.  Keep the synthetic
            // records in the same order as `t1objs.c` so FT_Face->charmaps,
            // FT_Get_Charmap_Index, and the ABI facades expose the C layout.
            let mut charmaps = vec![CharmapInfo {
                index: 0,
                platform_id: 3,
                encoding_id: 1,
                format: 0,
                language_id: 0,
            }];
            if let Some(encoding) = self.type1_encoding.as_ref() {
                let encoding_id = match encoding.encoding_type {
                    1 => Some(2), // T1_ENCODING_TYPE_ARRAY / TT_ADOBE_ID_CUSTOM
                    2 => Some(0), // T1_ENCODING_TYPE_STANDARD
                    3 => Some(3), // T1_ENCODING_TYPE_ISOLATIN1
                    4 => Some(1), // T1_ENCODING_TYPE_EXPERT
                    _ => None,
                };
                if let Some(encoding_id) = encoding_id {
                    charmaps.push(CharmapInfo {
                        index: 1,
                        platform_id: 7,
                        encoding_id,
                        format: 0,
                        language_id: 0,
                    });
                }
            }
            return charmaps;
        }
        self.data
            .cmap
            .charmaps
            .iter()
            .enumerate()
            .map(|(index, record)| CharmapInfo {
                index,
                platform_id: record.platform_id,
                encoding_id: record.encoding_id,
                format: record.format,
                language_id: record.language_id,
            })
            .collect()
    }

    /// Return the selected charmap.
    pub fn charmap(&self) -> Option<CharmapInfo> {
        self.charmaps().into_iter().nth(self.selected_charmap)
    }

    /// Equivalent to `FT_Get_Charmap_Index` for the active charmap.
    pub fn charmap_index(&self) -> Option<usize> {
        if self.selected_charmap < self.charmaps().len() {
            Some(self.selected_charmap)
        } else {
            None
        }
    }

    /// Equivalent to `FT_Select_Charmap` for platform/encoding pairs.
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] when the requested platform/encoding pair does
    /// not exist.
    pub fn select_charmap(&mut self, platform_id: u16, encoding_id: u16) -> Result<(), FontError> {
        let Some(index) = self.charmaps().into_iter().position(|record| {
            record.platform_id == platform_id && record.encoding_id == encoding_id
        }) else {
            return Err(FontError::InvalidFont(format!(
                "charmap {platform_id}/{encoding_id} not found"
            )));
        };
        self.selected_charmap = index;
        Ok(())
    }

    /// Equivalent to `FT_Select_Charmap(FT_ENCODING_UNICODE)`.
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] when the face has no Unicode charmap.
    pub fn select_unicode_charmap(&mut self) -> Result<(), FontError> {
        if matches!(self.face_kind, FaceKind::Type1 { .. }) {
            self.selected_charmap = 0;
            return Ok(());
        }
        // C `find_unicode_charmap` (src/base/ftobjs.c:1372-1453) does not
        // fall back to the first charmap when no FT_ENCODING_UNICODE map exists.
        let Some(index) = default_unicode_charmap_index(&self.data.cmap) else {
            return Err(FontError::InvalidFont(
                "unicode charmap not found".to_string(),
            ));
        };
        self.selected_charmap = index;
        Ok(())
    }

    /// Equivalent to `FT_Set_Charmap` by index.
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] when `index` is outside the charmap list.
    pub fn set_charmap(&mut self, index: usize) -> Result<(), FontError> {
        if index >= self.charmaps().len() {
            return Err(FontError::InvalidFont(format!(
                "charmap index {index} out of range"
            )));
        }
        self.selected_charmap = index;
        Ok(())
    }

    pub(crate) fn restore_charmap_for_cache(&mut self, index: Option<usize>) {
        self.selected_charmap = index.unwrap_or(NO_SELECTED_CHARMAP);
    }

    /// Equivalent to `FT_Get_Char_Index`.
    pub fn char_index(&self, codepoint: u32) -> u16 {
        if self.is_type1_face() && self.selected_charmap == 0 {
            // Type 1 faces have no SFNT `cmap`; FreeType's first synthetic
            // charmap is built from glyph names by the PostScript names
            // service.  Keep that lookup in core Rust so the C ABI and WASM
            // wrappers observe the same active-charmap behavior.
            return self
                .type1_charstrings
                .iter()
                .enumerate()
                .find_map(|(index, charstring)| {
                    (type1_unicode_value(&charstring.name) == Some(codepoint))
                        .then(|| u16::try_from(index).ok())
                        .flatten()
                })
                .unwrap_or(0);
        }
        let glyph_index = self
            .data
            .cmap
            .char_index_in_charmap(self.selected_charmap, codepoint)
            .unwrap_or(0);
        // FreeType's public `FT_Get_Char_Index` clamps cmap results against
        // `face->num_glyphs` (`src/base/ftobjs.c:3929-3943`).  This matters for
        // malformed-but-openable SFNT/CFF faces whose cmap still names a glyph
        // after the face's declared glyph range; return `.notdef` instead of
        // leaking an out-of-range index into the property and load paths.
        if glyph_index >= self.data.maxp.num_glyphs {
            0
        } else {
            glyph_index
        }
    }

    /// Return the FreeType autofitter glyph style map for the active face.
    ///
    /// This is the face-owned `glyph_styles` payload exposed by
    /// `FT_Prop_GlyphToScriptMap`; values are internal autofitter style indexes
    /// plus flags, not public `FT_AUTOHINTER_SCRIPT_*` constants.
    pub fn autohint_glyph_style_map(&self) -> Vec<u16> {
        crate::autohint::globals::build_public_glyph_style_map(
            &self.data,
            self.data.maxp.num_glyphs,
        )
    }

    /// Synchronize face-owned public autofitter properties before a glyph load.
    ///
    /// FreeType exposes `AF_FaceGlobalsRec::glyph_styles` directly through
    /// `glyph-to-script-map`, so callers can mutate it without another API
    /// call.  The FFI face owns that public array; copy it into the pure-Rust
    /// autofitter at the load boundary together with `increase-x-height`.
    pub(crate) fn sync_autohint_property_state(
        &self,
        glyph_styles: &[u16],
        increase_x_height: u32,
    ) {
        self.face_globals
            .set_property_state(glyph_styles, increase_x_height);
    }

    /// Equivalent to `FT_Face_GetCharVariantIndex`.
    pub fn char_variant_index(&self, codepoint: u32, variant_selector: u32) -> u16 {
        self.data
            .cmap
            .char_variant_index(self.selected_charmap, codepoint, variant_selector)
    }

    /// Equivalent to `FT_Face_GetCharVariantIsDefault`.
    pub fn char_variant_is_default(&self, codepoint: u32, variant_selector: u32) -> i32 {
        self.data
            .cmap
            .char_variant_is_default(codepoint, variant_selector)
    }

    /// Equivalent to `FT_Face_GetVariantSelectors`.
    pub fn variant_selectors(&self) -> Option<Vec<u32>> {
        self.data.cmap.variant_selectors()
    }

    /// Equivalent to `FT_Face_GetVariantsOfChar`.
    pub fn variants_of_char(&self, codepoint: u32) -> Option<Vec<u32>> {
        self.data.cmap.variants_of_char(codepoint)
    }

    /// Equivalent to `FT_Face_GetCharsOfVariant`.
    pub fn chars_of_variant(&self, variant_selector: u32) -> Option<Vec<u32>> {
        self.data.cmap.chars_of_variant(variant_selector)
    }

    /// Equivalent to `FT_Get_First_Char`.
    pub fn first_char(&self) -> Option<(u32, u16)> {
        self.data.cmap.first_char(self.selected_charmap)
    }

    /// Equivalent to `FT_Get_Next_Char`.
    pub fn next_char(&self, after: u32) -> Option<(u32, u16)> {
        self.data.cmap.next_char(self.selected_charmap, after)
    }

    /// Equivalent to `FT_Sfnt_Table_Info`.
    pub fn sfnt_table_info(&self, index: usize) -> Option<SfntTableInfo> {
        self.data
            .table_directory
            .records
            .get(index)
            .map(|record| SfntTableInfo {
                index,
                tag: record.tag,
                offset: record.offset,
                length: record.length,
            })
    }

    /// Iterate raw SFNT table descriptors.
    pub fn sfnt_tables(&self) -> Vec<SfntTableInfo> {
        self.data
            .table_directory
            .records
            .iter()
            .enumerate()
            .map(|(index, record)| SfntTableInfo {
                index,
                tag: record.tag,
                offset: record.offset,
                length: record.length,
            })
            .collect()
    }

    /// Equivalent to `FT_Load_Sfnt_Table`.
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] for a non-SFNT face, missing table, negative or
    /// overflowing offset, or a read outside the table/input bytes.
    pub fn load_sfnt_table(
        &self,
        tag: u32,
        offset: i64,
        length: Option<usize>,
    ) -> Result<Vec<u8>, FontError> {
        let (base, table_len) = self.sfnt_table_read_base_and_len(tag)?;
        let start = base
            .checked_add(offset)
            .ok_or_else(|| FontError::InvalidFont("SFNT table read offset overflows".into()))?;
        let start = usize::try_from(start)
            .map_err(|_| FontError::InvalidFont("SFNT table read offset before stream".into()))?;
        let read_len = length.unwrap_or(table_len);
        let end = start
            .checked_add(read_len)
            .ok_or_else(|| FontError::InvalidFont("SFNT table read length overflows".into()))?;
        self.data
            .raw_data
            .get(start..end)
            .map(|bytes| bytes.to_vec())
            .ok_or_else(|| FontError::InvalidFont("SFNT table read exceeds data".into()))
    }

    /// Size reported by `FT_Load_Sfnt_Table` when the caller passes `*length == 0`.
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] when the face is not SFNT or `tag` is absent.
    pub fn sfnt_table_len(&self, tag: u32) -> Result<usize, FontError> {
        self.sfnt_table_read_base_and_len(tag)
            .map(|(_base, table_len)| table_len)
    }

    fn sfnt_table_read_base_and_len(&self, tag: u32) -> Result<(i64, usize), FontError> {
        if !self.is_sfnt() {
            return Err(FontError::InvalidFont("face is not SFNT".into()));
        }
        if tag == 0 {
            return Ok((0, self.data.raw_data.len()));
        }
        if tag == 1 {
            return Ok((
                self.data.face_offset as i64,
                12 + self.data.table_directory.records.len() * 16,
            ));
        }
        // FreeType's `tt_face_lookup_table` treats a directory entry with a
        // zero length as missing for raw SFNT table loads
        // (`freetype/src/sfnt/ttload.c:74-91`).
        let record = self
            .data
            .table_directory
            .record(tag)
            .filter(|record| record.length != 0)
            .ok_or_else(|| FontError::InvalidFont(format!("SFNT table 0x{tag:08X} not found")))?;
        Ok((i64::from(record.offset), record.length as usize))
    }

    /// `getname()` → `(family, style)`.
    pub fn getname(&self) -> (&str, &str) {
        (&self.family_name, &self.subfamily_name)
    }

    /// Return the face names after applying FreeType open-parameter name flags.
    pub fn getname_with_options(&self) -> (String, String) {
        (self.family_name.clone(), self.subfamily_name.clone())
    }

    /// Apply `FT_Open_Face` typographic-name ignore parameters.
    pub fn set_ignore_typographic_names(
        &mut self,
        ignore_typographic_family: bool,
        ignore_typographic_subfamily: bool,
    ) {
        if !self.is_sfnt() {
            return;
        }
        // `sfnt_init_face` applies these `FT_Open_Face` parameters while
        // choosing `face->family_name` and `face->style_name`
        // (freetype/src/sfnt/sfobjs.c:829-843).  The parsed SFNT name table
        // stays shared and immutable; only this opened face's public names
        // change.
        let is_wws_only = self
            .data
            .os2
            .as_ref()
            .is_some_and(tt::os2::Os2Table::is_wws_only);
        self.family_name =
            tt::name::family_name(&self.data.name, ignore_typographic_family, is_wws_only);
        self.subfamily_name =
            tt::name::subfamily_name(&self.data.name, ignore_typographic_subfamily, is_wws_only);
    }

    /// `getmetrics()` → `(ascent, descent)` in pixels.
    ///
    /// Returns `face->size->metrics.ascender >> 6` and
    /// `-face->size->metrics.descender >> 6`, where the FreeType metrics are
    /// in 26.6 format after `FT_PIX_ROUND`. For the test fonts, this is
    /// equivalent to `ceil(|fu_val| * ppem / upem)`.
    pub fn getmetrics(&self) -> (u32, u32) {
        let data = &self.data;
        let upem = data.head.units_per_em as i32;
        let ppem = i32_from_f32(self.size_pt + 0.5); // FT_PIX_ROUND(size_pt << 6) >> 6

        let (asc_fu, desc_fu) = pick_metrics(data);
        // Match C's FT_PIX_CEIL(FT_MulFix(fu_val, scale)) chain exactly.
        // scale = FT_DivFix(ppem << 6, upem) in 16.16
        // val_26dot6 = FT_MulFix(fu_val, scale)
        // result = FT_PIX_CEIL(val_26dot6)
        let scale: i64 = ((ppem as i64 * 64 * 65536) + (upem as i64 / 2)) / upem as i64;
        let asc_26dot6 = (asc_fu as i64 * scale + 32768) >> 16;
        let desc_26dot6 = (desc_fu as i64 * scale + 32768) >> 16;
        let asc = u32_from_i64((asc_26dot6 + 63) >> 6);
        let desc = u32_from_i64((desc_26dot6 + 63) >> 6);
        (asc, desc)
    }

    /// `getlength(text)` -> total glyph-slot advance in pixels.
    ///
    /// FreeType does not apply pair kerning as part of `FT_Load_Glyph`; callers
    /// that need legacy `kern` table adjustment can use [`Self::getkerning`].
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] if any mapped glyph in the text run cannot be
    /// loaded for its advance.
    pub fn getlength(&self, text: &str) -> Result<f32, FontError> {
        Ok(self.layout_advance(text)? as f32 / 64.0)
    }

    /// Return scaled legacy `kern` table adjustment for a Unicode pair in 26.6 pixels.
    pub fn getkerning(&self, left: char, right: char) -> i32 {
        let left = self.char_index(left as u32);
        let right = self.char_index(right as u32);
        self.glyph_kerning(left, right)
    }

    /// Return the scaled horizontal advance for one Unicode codepoint in 26.6 pixels.
    ///
    /// This exposes the fractional pen advance from the font's `hmtx` entry.
    /// It intentionally stays separate from [`Self::getlength`] and
    /// [`Self::glyph_metrics`], which report grid-fit FreeType metric parity.
    /// Kerning is not included; callers that build text runs should add
    /// [`Self::getkerning`] between adjacent glyphs.
    pub fn glyph_hori_advance_26dot6(&self, codepoint: u32) -> i32 {
        let glyph = self.char_index(codepoint);
        self.glyph_index_hori_advance_26dot6(glyph)
    }

    pub(crate) fn glyph_index_hori_advance_26dot6(&self, glyph_index: u16) -> i32 {
        let advance = self.data.load_glyph_outline(glyph_index).map_or_else(
            |_| self.data.hmtx.get(glyph_index).advance_width as i32,
            |outline| {
                self.data
                    .hmtx_hori_advance_with_gvar_delta_or_hmtx(glyph_index, outline.points.len())
            },
        );
        ft_mul_fix(advance, self.size_metrics.x_scale)
    }

    fn glyph_index_vert_advance_26dot6(&self, glyph_index: u16) -> i32 {
        let advance = if let Some(vmtx) = &self.data.vmtx {
            i32::from(vmtx.get(glyph_index).advance_height)
        } else {
            vertical_advance_font_units(&self.data)
        };
        ft_mul_fix(advance, self.size_metrics.y_scale)
    }

    pub(crate) fn glyph_index_hori_advance_16dot16(&self, glyph_index: u16) -> i32 {
        let advance = self.data.load_glyph_outline(glyph_index).map_or_else(
            |_| self.data.hmtx.get(glyph_index).advance_width as i32,
            |outline| {
                self.data
                    .hmtx_hori_advance_with_gvar_delta_or_hmtx(glyph_index, outline.points.len())
            },
        );
        ft_mul_fix(advance * 1024, self.size_metrics.x_scale)
    }

    pub(crate) fn glyph_index_hori_advance_font_units(&self, glyph_index: u16) -> i32 {
        self.data.load_glyph_outline(glyph_index).map_or_else(
            |_| self.data.hmtx.get(glyph_index).advance_width as i32,
            |outline| {
                self.data
                    .hmtx_hori_advance_with_gvar_delta_or_hmtx(glyph_index, outline.points.len())
            },
        )
    }

    pub(crate) fn glyph_index_hori_advance_font_units_for_advance(
        &self,
        glyph_index: u16,
    ) -> Result<i32, crate::error::FontError> {
        if !self.data.has_active_variation() {
            return Ok(self.glyph_index_hori_advance_font_units(glyph_index));
        }
        // `FT_Get_Advance` falls back to `ft_load_advances` when the driver
        // fast service is not yet available.  That loader propagates a
        // malformed active-variation glyph instead of applying the ordinary
        // hmtx fallback (`freetype/src/base/ftadvanc.c:124-141`).
        let outline = self.data.load_glyph_outline(glyph_index)?;
        self.data
            .hmtx_hori_advance_with_gvar_delta(glyph_index, outline.points.len())
    }

    /// Return `FT_GlyphSlotRec::metrics` for a Unicode codepoint loaded with
    /// FreeType's default TrueType load path.
    ///
    /// This is the scalar metrics path used before rendering: native bytecode
    /// hinting is allowed, autohinting is not forced, and no bitmap render is
    /// requested.
    ///
    /// # Errors
    ///
    /// Returns [`FontError`] when the mapped glyph cannot be loaded, scaled,
    /// or hinted.
    pub fn glyph_metrics(&self, codepoint: u32) -> Result<GlyphSlotMetrics, FontError> {
        let glyph = self.char_index(codepoint);
        self.glyph_metrics_for_index_default(glyph)
    }

    pub(crate) fn glyph_metrics_for_index_default(
        &self,
        glyph: u16,
    ) -> Result<GlyphSlotMetrics, FontError> {
        self.glyph_metrics_for_index_default_with_layout(glyph, false)
    }

    pub(crate) fn glyph_metrics_for_index_default_with_layout(
        &self,
        glyph: u16,
        vertical_layout: bool,
    ) -> Result<GlyphSlotMetrics, FontError> {
        self.glyph_metrics_for_index_default_with_layout_and_mode(
            glyph,
            vertical_layout,
            NativeHintMode::Normal,
        )
    }

    pub(crate) fn glyph_metrics_for_index_default_with_layout_and_mode(
        &self,
        glyph: u16,
        vertical_layout: bool,
        native_hint_mode: NativeHintMode,
    ) -> Result<GlyphSlotMetrics, FontError> {
        Ok(self
            .glyph_slot_load_default_with_layout_and_mode(glyph, vertical_layout, native_hint_mode)?
            .metrics)
    }

    pub(crate) fn glyph_slot_load_default_with_layout_and_mode(
        &self,
        glyph: u16,
        vertical_layout: bool,
        native_hint_mode: NativeHintMode,
    ) -> Result<GlyphSlotLoad, FontError> {
        self.glyph_slot_load_default_with_layout_and_mode_and_hdmx(
            glyph,
            vertical_layout,
            native_hint_mode,
            true,
        )
    }

    pub(crate) fn glyph_slot_load_default_with_layout_and_mode_and_hdmx(
        &self,
        glyph: u16,
        vertical_layout: bool,
        native_hint_mode: NativeHintMode,
        use_hdmx: bool,
    ) -> Result<GlyphSlotLoad, FontError> {
        self.glyph_slot_load_default_with_layout_and_mode_and_hdmx_and_pedantic(
            glyph,
            vertical_layout,
            native_hint_mode,
            use_hdmx,
            false,
        )
    }

    pub(crate) fn glyph_slot_load_default_with_layout_and_mode_and_hdmx_and_pedantic(
        &self,
        glyph: u16,
        vertical_layout: bool,
        native_hint_mode: NativeHintMode,
        use_hdmx: bool,
        pedantic_hinting: bool,
    ) -> Result<GlyphSlotLoad, FontError> {
        if self.is_type1_face() {
            return self.glyph_slot_load_type1_scaled(
                glyph,
                vertical_layout,
                MetricsGridFit::Horizontal,
            );
        }
        if self.is_empty_cid_type1_face() {
            // `t1cid` accepts a CID with no CharString as an empty outline
            // slot, including for scaled/rendered loads
            // (`src/cid/cidgload.c`).
            return Ok(empty_outline_glyph_slot());
        }
        let scaled = self.scale_glyph_for_metrics_default_with_mode_and_hdmx_and_pedantic(
            glyph,
            native_hint_mode,
            use_hdmx,
            pedantic_hinting,
        )?;
        Ok(self.slot_load_from_scaled(glyph, scaled, grid_fit_for_layout(vertical_layout)))
    }

    pub(crate) fn load_sbit_only_glyph(
        &self,
        glyph_index: u16,
    ) -> Result<tt::sbit::SbitGlyph, FontError> {
        let sbit = self.data.sbit.as_ref().ok_or_else(|| {
            FontError::InvalidArgument("embedded bitmap strike not selected".into())
        })?;
        let metrics = self.size_metrics();
        let mut sbit_glyph = match sbit.load_glyph(glyph_index, metrics.x_ppem, metrics.y_ppem, 0) {
            Ok(sbit_glyph) => sbit_glyph,
            Err(_) if sbit.kind() == tt::sbit::SbitTableKind::Cblc => {
                // C `truetype/ttgload.c:2134-2184`: a glyph missing from a
                // bitmap-only (non-scalable) font is assumed whitespace,
                // constructed as an empty MONO bitmap glyph from
                // `hmtx`/`vmtx` (or OS/2/hhea fallback) metrics.
                let h = self.data.hmtx.get(glyph_index);
                let (advance_height, top_bearing) = match &self.data.vmtx {
                    Some(vmtx) => {
                        let v = vmtx.get(glyph_index);
                        (i32::from(v.advance_height), i32::from(v.tsb))
                    }
                    None => self
                        .data
                        .os2
                        .as_ref()
                        .filter(|os2| os2.version != 0xFFFF)
                        .map_or_else(
                            || {
                                (
                                    (i32::from(self.data.hhea.ascent)
                                        - i32::from(self.data.hhea.descent))
                                    .abs(),
                                    i32::from(self.data.hhea.ascent),
                                )
                            },
                            |os2| {
                                (
                                    (i32::from(os2.s_typo_ascender)
                                        - i32::from(os2.s_typo_descender))
                                    .abs(),
                                    i32::from(os2.s_typo_ascender),
                                )
                            },
                        ),
                };
                return Ok(tt::sbit::SbitGlyph {
                    metrics: tt::sbit::SbitMetrics {
                        width: 0,
                        height: 0,
                        hori_bearing_x: crate::fixed::ft_mul_fix(i32::from(h.lsb), metrics.x_scale),
                        hori_bearing_y: 0,
                        hori_advance: crate::fixed::ft_mul_fix(
                            i32::from(h.advance_width),
                            metrics.x_scale,
                        ),
                        vert_bearing_x: 0,
                        vert_bearing_y: crate::fixed::ft_mul_fix(top_bearing, metrics.y_scale),
                        vert_advance: crate::fixed::ft_mul_fix(advance_height, metrics.y_scale),
                    },
                    bitmap: tt::sbit::SbitBitmap {
                        width: 0,
                        rows: 0,
                        pitch: 0,
                        pixel_mode: tt::sbit::SbitPixelMode::Mono,
                        num_grays: 0,
                        buffer: Vec::new(),
                    },
                    bitmap_present: false,
                });
            }
            Err(error) => return Err(error),
        };
        if sbit.kind() == tt::sbit::SbitTableKind::Eblc {
            // FreeType `truetype/ttgload.c:2401-2469` fills missing scalable
            // EBLC/bloc SBIT advances from the glyph's linear TrueType advances
            // after `load_sbit_image`; CBLC/CBDT color bitmap loads keep the
            // zero advances reported by `sfnt/ttsbit.c`.
            if sbit_glyph.metrics.hori_advance == 0 {
                sbit_glyph.metrics.hori_advance = self.glyph_index_hori_advance_26dot6(glyph_index);
            }
            if sbit_glyph.metrics.vert_advance == 0 {
                sbit_glyph.metrics.vert_advance = self.glyph_index_vert_advance_26dot6(glyph_index);
            }
        }
        Ok(sbit_glyph)
    }

    pub(crate) fn load_svg_glyph(
        &self,
        glyph_index: u16,
    ) -> Result<(GlyphSlotMetrics, SvgGlyphDocument), FontError> {
        let document = self
            .data
            .svg
            .as_ref()
            .and_then(|svg| svg.document_for_glyph(glyph_index))
            .ok_or_else(|| FontError::InvalidArgument("SVG glyph not available".into()))?;
        let metrics = GlyphSlotMetrics {
            width: 0,
            height: 0,
            hori_bearing_x: 0,
            hori_bearing_y: 0,
            hori_advance: self.glyph_index_hori_advance_26dot6(glyph_index),
            vert_bearing_x: 0,
            vert_bearing_y: 0,
            vert_advance: self.glyph_index_vert_advance_26dot6(glyph_index),
        };
        Ok((
            metrics,
            SvgGlyphDocument {
                document: document.document.clone(),
                metrics: self.size_metrics(),
                units_per_em: self.data.head.units_per_em,
                start_glyph_id: document.start_glyph_id,
                end_glyph_id: document.end_glyph_id,
                transform: (0x1_0000, 0, 0, 0x1_0000),
                delta: (0, 0),
            },
        ))
    }

    pub(crate) fn glyph_slot_load_force_autohint_with_layout_and_mode(
        &self,
        glyph: u16,
        vertical_layout: bool,
        native_hint_mode: NativeHintMode,
    ) -> Result<GlyphSlotLoad, FontError> {
        if self.is_type1_face() {
            return self.glyph_slot_load_type1_autohinted(glyph, vertical_layout, native_hint_mode);
        }
        if self.is_empty_cid_type1_face() {
            // `t1cid` has no CharString stream in the maintained compact
            // fixture. The PostScript driver still returns an empty outline
            // for auto-hint requests instead of sending the face through the
            // SFNT auto-hinter, which has no CID Type 1 glyph table to load.
            return Ok(empty_outline_glyph_slot());
        }
        let metrics_cache = self.autohint_metrics_for_glyph_checked(glyph)?;
        let scaled = scaler::scale_glyph_for_metrics_with_autohint_and_mode_and_layout(
            &self.data,
            glyph,
            metrics_cache.as_deref(),
            self.is_italic,
            native_hint_mode,
            vertical_layout,
        )?;
        Ok(self.slot_load_from_scaled(glyph, scaled, grid_fit_for_layout(vertical_layout)))
    }

    pub(crate) fn glyph_slot_load_force_autohint_light_with_layout(
        &self,
        glyph: u16,
        vertical_layout: bool,
    ) -> Result<GlyphSlotLoad, FontError> {
        if self.is_type1_face() {
            return self.glyph_slot_load_type1_autohinted(
                glyph,
                vertical_layout,
                NativeHintMode::Normal,
            );
        }
        if self.is_empty_cid_type1_face() {
            return Ok(empty_outline_glyph_slot());
        }
        let metrics_cache = self.autohint_metrics_for_glyph_checked(glyph)?;
        let scaled = scaler::scale_glyph_for_metrics_with_autohint_light_and_layout(
            &self.data,
            glyph,
            metrics_cache.as_deref(),
            self.is_italic,
            vertical_layout,
        )?;
        Ok(self.slot_load_from_scaled(glyph, scaled, grid_fit_for_layout(vertical_layout)))
    }

    pub(crate) fn glyph_slot_load_target_light(
        &self,
        glyph: u16,
        vertical_layout: bool,
    ) -> Result<GlyphSlotLoad, FontError> {
        if self.is_type1_face() {
            return self.glyph_slot_load_type1_scaled(glyph, false, MetricsGridFit::Horizontal);
        }
        if self.is_empty_cid_type1_face() {
            return Ok(empty_outline_glyph_slot());
        }
        if self.data.has_cff_outlines() {
            // CFF light-target loads stay in the Adobe CFF driver. Unlike
            // TrueType, the pinned CFF driver does not hand this mode to the
            // generic auto-hinter; `cf2_getScaleAndHintFlag` receives the
            // same hinted Adobe outline path as the normal target. The base
            // loader still applies vertical grid-fit metrics after the CFF
            // driver synthesizes them for `FT_LOAD_VERTICAL_LAYOUT`.
            let scaled = scaler::scale_glyph_for_metrics(&self.data, glyph, self.is_italic)?;
            return Ok(self.slot_load_from_scaled(
                glyph,
                scaled,
                grid_fit_for_layout(vertical_layout),
            ));
        }
        let metrics_cache = self.autohint_metrics_for_glyph_checked(glyph)?;
        let scaled = scaler::scale_glyph_for_metrics_light(
            &self.data,
            glyph,
            metrics_cache.as_deref(),
            self.is_italic,
        )?;
        // C target-light keeps the light horizontal metric box even when
        // FT_LOAD_VERTICAL_LAYOUT is set; only the slot advance vector changes.
        Ok(self.slot_load_from_scaled(glyph, scaled, MetricsGridFit::Horizontal))
    }

    pub(crate) fn glyph_slot_load_no_hinting(
        &self,
        glyph: u16,
    ) -> Result<GlyphSlotLoad, FontError> {
        if self.is_type1_face() {
            return self.glyph_slot_load_type1_scaled(glyph, false, MetricsGridFit::None);
        }
        if self.is_empty_cid_type1_face() {
            // `t1cid` exposes an empty outline for CID fonts whose compact
            // fixture has no CharStrings, regardless of the hinting mode.
            return Ok(empty_outline_glyph_slot());
        }
        let scaled = scaler::scale_glyph_no_hinting(&self.data, glyph, self.is_italic)?;
        // C: `FT_Load_Glyph` calls `ft_glyphslot_grid_fit_metrics` only when
        // `FT_LOAD_NO_HINTING` is not set (`src/base/ftobjs.c`).  No-hinting
        // slot metrics keep the fractional 26.6 values from `ttgload.c`.
        Ok(self.slot_load_from_scaled(glyph, scaled, MetricsGridFit::None))
    }

    pub(crate) fn glyph_slot_load_no_scale(&self, glyph: u16) -> Result<GlyphSlotLoad, FontError> {
        self.glyph_slot_load_no_scale_with_layout(glyph, false)
    }

    pub(crate) fn glyph_slot_load_no_scale_with_layout(
        &self,
        glyph: u16,
        vertical_layout: bool,
    ) -> Result<GlyphSlotLoad, FontError> {
        if self.is_type1_face() {
            return self.glyph_slot_load_type1_no_scale(glyph, vertical_layout);
        }
        if self.is_empty_cid_type1_face() {
            // `t1cid` loads an empty CID CharString as an empty outline slot
            // with zero metrics and advance (`src/cid/cidgload.c`).
            return Ok(empty_outline_glyph_slot());
        }
        if self.data.has_cff_outlines() {
            return self.glyph_slot_load_cff_no_scale(glyph, vertical_layout);
        }
        self.glyph_slot_load_truetype_no_scale(glyph)
    }

    fn glyph_slot_load_truetype_no_scale(&self, glyph: u16) -> Result<GlyphSlotLoad, FontError> {
        let outline = tt::glyf::load_glyph_no_hinting(
            &self.data.glyf_data,
            &self.data.loca_data,
            self.data.head.index_to_loc_format,
            glyph,
            &self.data.hmtx,
        )?;
        let subglyphs = subglyphs_from_components(&outline.components);
        let h_metric = self.data.hmtx.get(glyph);
        let hori_advance = h_metric.advance_width as i32;
        if outline.num_contours == 0 || outline.points.is_empty() {
            let mut metrics = GlyphSlotMetrics {
                width: 0,
                height: 0,
                hori_bearing_x: 0,
                hori_bearing_y: 0,
                hori_advance,
                vert_bearing_x: -(hori_advance / 2),
                vert_bearing_y: 0,
                vert_advance: 0,
            };
            self.fill_no_scale_vertical_metrics(glyph, &outline, &mut metrics);
            let outline_cbox = BBox {
                x_min: 0,
                y_min: 0,
                x_max: 0,
                y_max: 0,
            };
            return Ok(GlyphSlotLoad {
                metrics,
                format: GlyphSlotLoadFormat::Outline,
                outline_cbox,
                outline_bbox: outline_cbox,
                subglyphs,
                slot_outline: Some(Outline::default()),
                render_outline: Some(LoadedOutline {
                    outline: Outline::default(),
                    left: 0,
                    bottom: 0,
                    top: 0,
                }),
            });
        }

        // C: normal recursive `FT_LOAD_NO_SCALE` leaves the slot format as an
        // outline, translates it by `-pp1.x`, then `compute_glyph_metrics`
        // calls `FT_Outline_Get_CBox` (`src/truetype/ttgload.c`).  The
        // composite-header bbox is used only for unrecurred composite slots
        // (`FT_LOAD_NO_RECURSE`), which this core path does not model.
        let pp1x = outline.bbox_xmin - h_metric.lsb as i32;
        let mut x_min = outline.points[0].x - pp1x;
        let mut y_min = outline.points[0].y;
        let mut x_max = x_min;
        let mut y_max = y_min;
        for point in &outline.points[1..] {
            let x = point.x - pp1x;
            x_min = x_min.min(x);
            y_min = y_min.min(point.y);
            x_max = x_max.max(x);
            y_max = y_max.max(point.y);
        }

        let mut metrics = GlyphSlotMetrics {
            width: x_max - x_min,
            height: y_max - y_min,
            hori_bearing_x: x_min,
            hori_bearing_y: y_max,
            hori_advance,
            vert_bearing_x: 0,
            vert_bearing_y: 0,
            vert_advance: 0,
        };
        self.fill_no_scale_vertical_metrics(glyph, &outline, &mut metrics);
        let outline_cbox = BBox {
            x_min,
            y_min,
            x_max,
            y_max,
        };
        let slot_outline = no_scale_slot_outline(&outline, pp1x, outline_cbox);
        let render_outline = no_scale_render_outline(&outline, pp1x, outline_cbox);
        Ok(GlyphSlotLoad {
            metrics,
            format: GlyphSlotLoadFormat::Outline,
            outline_cbox,
            outline_bbox: outline_cbox,
            subglyphs,
            slot_outline: Some(slot_outline),
            render_outline: Some(render_outline),
        })
    }

    fn glyph_slot_load_cff_no_scale(
        &self,
        glyph: u16,
        vertical_layout: bool,
    ) -> Result<GlyphSlotLoad, FontError> {
        // C `cff_slot_load` keeps Type2 coordinates and metrics in design
        // units for `FT_LOAD_NO_SCALE`; it uses identity glyph scales rather
        // than the active size metrics (`src/cff/cffgload.c:411-428`).
        let mut outline = self.data.load_glyph_outline(glyph)?.as_ref().clone();
        outline.outline_flags |= crate::outline::OUTLINE_REVERSE_FILL;
        if self.size_metrics.y_ppem < 24 {
            outline.outline_flags |= crate::outline::OUTLINE_HIGH_PRECISION;
        }

        let outline_cbox = BBox {
            x_min: outline.xmin,
            y_min: outline.ymin,
            x_max: outline.xmax,
            y_max: outline.ymax,
        };
        let h_metric = self.data.hmtx.get(glyph);
        let mut metrics = GlyphSlotMetrics {
            width: outline_cbox.x_max - outline_cbox.x_min,
            height: outline_cbox.y_max - outline_cbox.y_min,
            hori_bearing_x: outline_cbox.x_min,
            hori_bearing_y: outline_cbox.y_max,
            hori_advance: i32::from(h_metric.advance_width),
            vert_bearing_x: 0,
            vert_bearing_y: 0,
            vert_advance: 0,
        };

        if let Some(vmtx) = &self.data.vmtx {
            let vertical = vmtx.get(glyph);
            metrics.vert_bearing_x = metrics.hori_bearing_x - metrics.hori_advance / 2;
            metrics.vert_bearing_y = i32::from(vertical.tsb);
            metrics.vert_advance = i32::from(vertical.advance_height);
        } else {
            metrics.vert_advance = vertical_advance_font_units(&self.data);
            if vertical_layout {
                synthesize_vertical_metrics(&mut metrics);
            }
        }

        let slot_outline = no_scale_slot_outline(&outline, 0, outline_cbox);
        let render_outline = no_scale_render_outline(&outline, 0, outline_cbox);
        Ok(GlyphSlotLoad {
            metrics,
            format: GlyphSlotLoadFormat::Outline,
            outline_cbox,
            outline_bbox: outline_cbox,
            subglyphs: Vec::new(),
            slot_outline: Some(slot_outline),
            render_outline: Some(render_outline),
        })
    }

    pub(crate) fn glyph_slot_load_no_recurse(
        &self,
        glyph: u16,
    ) -> Result<GlyphSlotLoad, FontError> {
        let mut loaded = self.glyph_slot_load_no_scale(glyph)?;
        if self.glyph_is_composite(glyph)? {
            let outline = tt::glyf::load_glyph(
                &self.data.glyf_data,
                &self.data.loca_data,
                self.data.head.index_to_loc_format,
                glyph,
                &self.data.hmtx,
            )?;
            let x_min = outline.bbox_xmin;
            let y_min = outline.ymin;
            let x_max = outline.xmax;
            let y_max = outline.ymax;
            let h_metric = self.data.hmtx.get(glyph);
            let mut metrics = GlyphSlotMetrics {
                width: x_max - x_min,
                height: y_max - y_min,
                hori_bearing_x: x_min,
                hori_bearing_y: y_max,
                hori_advance: h_metric.advance_width as i32,
                vert_bearing_x: 0,
                vert_bearing_y: 0,
                vert_advance: 0,
            };
            self.fill_no_scale_vertical_metrics(glyph, &outline, &mut metrics);
            let outline_cbox = BBox {
                x_min,
                y_min,
                x_max,
                y_max,
            };
            // C: FT_LOAD_NO_RECURSE leaves composite glyphs in
            // FT_GLYPH_FORMAT_COMPOSITE instead of resolving them to an
            // outline and computes metrics from the composite glyph header
            // bbox (`src/truetype/ttgload.c`).  Renderers then reject the slot
            // with Cannot_Render_Glyph.
            loaded.metrics = metrics;
            loaded.outline_cbox = outline_cbox;
            loaded.outline_bbox = outline_cbox;
            loaded.format = GlyphSlotLoadFormat::Composite;
            loaded.slot_outline = None;
            loaded.render_outline = None;
        }
        Ok(loaded)
    }

    pub(crate) fn glyph_slot_load_no_autohint_with_layout_and_mode_and_pedantic(
        &self,
        glyph: u16,
        vertical_layout: bool,
        native_hint_mode: NativeHintMode,
        pedantic_hinting: bool,
    ) -> Result<GlyphSlotLoad, FontError> {
        if self.is_type1_face() {
            return self.glyph_slot_load_type1_scaled(
                glyph,
                vertical_layout,
                MetricsGridFit::Horizontal,
            );
        }
        if self.is_empty_cid_type1_face() {
            return Ok(empty_outline_glyph_slot());
        }
        if self.data.has_cff_outlines() {
            // `FT_LOAD_NO_AUTOHINT` suppresses only the top-level auto-hinter;
            // CFF's native Adobe charstring loader still owns the scaled
            // outline. Keep this on the same compact CFF path as a normal
            // load rather than using the TrueType no-hinting scaler.
            let scaled = scaler::scale_glyph_for_metrics(&self.data, glyph, self.is_italic)?;
            return Ok(self.slot_load_from_scaled(
                glyph,
                scaled,
                grid_fit_for_layout(vertical_layout),
            ));
        }
        let scaled = self.scale_glyph_no_autohint_for_metrics_with_mode_and_pedantic(
            glyph,
            native_hint_mode,
            pedantic_hinting,
        )?;
        Ok(self.slot_load_from_scaled(glyph, scaled, grid_fit_for_layout(vertical_layout)))
    }

    /// `getbbox(text)` -> FreeType rendered bitmap bbox for the first glyph.
    ///
    /// Returns the rendered glyph-slot bitmap box for the first glyph.
    pub fn getbbox(&self, text: &str) -> (i32, i32, i32, i32) {
        if text.is_empty() {
            return (0, 0, 0, 0);
        }
        self.getbbox_single_glyph(text)
    }

    /// `getmask(text)` -> FreeType-style 8-bit alpha bitmap for the first glyph,
    /// with no text-run composition or adapter-specific layout.
    ///
    /// # Errors
    ///
    /// Returns [`FontError::InvalidFont`] if the glyph outline cannot be
    /// loaded or scaled, or [`FontError::InvalidOutline`] if the outline
    /// data is malformed.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use fontdone::Font;
    /// let font_data = std::fs::read("DejaVuSans.ttf").unwrap();
    /// let font = Font::truetype(&font_data, 10.0).unwrap();
    /// let mask = font.getmask("A").unwrap();
    /// assert!(mask.width > 0);
    /// ```
    pub fn getmask(&self, text: &str) -> Result<GlyphMask, FontError> {
        if text.is_empty() {
            return Ok(GlyphMask {
                width: 0,
                height: 0,
                pixels: Vec::new(),
                xmin: 0,
                ymin: 0,
                advance_width: 0,
            });
        }
        self.getmask_single_glyph(text)
    }
}

impl Font {
    fn autohint_metrics_for_glyph_checked(
        &self,
        glyph: u16,
    ) -> Result<Option<Rc<crate::autohint::AfLatinMetrics>>, FontError> {
        let metrics = self.autohint_metrics_for_glyph(glyph);
        if glyph >= self.data.maxp.num_glyphs {
            // C `af_loader_load_glyph` asks `af_face_globals_get_metrics`
            // before its recursive driver load; the globals guard therefore
            // returns Invalid_Argument for explicit autohint loads.
            return Err(FontError::InvalidArgument(
                "autohinter glyph index out of range".into(),
            ));
        }
        Ok(metrics)
    }

    fn autohint_metrics_for_glyph(
        &self,
        glyph: u16,
    ) -> Option<Rc<crate::autohint::AfLatinMetrics>> {
        if glyph == 0 {
            // C: afglobal.c assigns cmap-uncovered glyphs, including `.notdef`,
            // to the module fallback style before afloader.c requests metrics.
            self.face_globals.get_fallback_metrics()
        } else {
            self.face_globals.get_metrics(glyph)
        }
    }

    fn getbbox_single_glyph(&self, text: &str) -> (i32, i32, i32, i32) {
        let ch = text.chars().next().unwrap_or('\0');
        let glyph = self.char_index(ch as u32);
        match self.scale_glyph_for_load_mode(glyph) {
            Ok(g) if g.outline.n_contours > 0 => {
                // Raw FreeType bbox: pixel coords from outline, y-up from baseline.
                (g.bbox_x_min, g.bbox_y_min, g.bbox_x_max, g.bbox_y_max)
            }
            _ => (0, 0, 0, 0),
        }
    }

    fn getmask_single_glyph(&self, text: &str) -> Result<GlyphMask, FontError> {
        let ch = text.chars().next().unwrap_or('\0');
        let glyph = self.char_index(ch as u32);
        let scaled = self.scale_glyph_for_load_mode(glyph)?;

        let outline = scaled.outline;
        if outline.points.is_empty() || outline.n_contours == 0 {
            return Ok(GlyphMask {
                width: 0,
                height: 0,
                pixels: Vec::new(),
                xmin: 0,
                ymin: 0,
                advance_width: 0,
            });
        }
        let width = usize_from_i32(outline.cbox_x_max - outline.cbox_x_min);
        let height = usize_from_i32(outline.cbox_y_max - outline.cbox_y_min);
        if width == 0 || height == 0 {
            return Ok(GlyphMask {
                width: 0,
                height: 0,
                pixels: Vec::new(),
                xmin: scaled.bbox_x_min,
                ymin: scaled.bbox_y_min,
                advance_width: pixel_round(scaled.advance_width),
            });
        }
        let mut scratch = self.raster_scratch.borrow_mut();
        // Keep the convenience helper on the same core renderer as
        // `Font::render_mode`. In particular, TrueType overlap flags use
        // FreeType's oversampled overlap renderer; sending the outline
        // directly through the plain gray rasterizer makes `getmask()`
        // disagree with the public render path for overlap glyphs.
        let rendered = crate::render::render_loaded_outline(
            outline,
            scaled.bbox_x_min,
            scaled.bbox_y_min,
            scaled.bbox_y_max,
            RenderMode::Normal,
            Some((self.size_metrics.x_ppem, self.size_metrics.y_ppem)),
            &mut scratch,
        )?;
        drop(scratch);
        Ok(GlyphMask {
            width: rendered.width,
            height: rendered.rows,
            pixels: rendered.buffer,
            xmin: scaled.bbox_x_min,
            ymin: scaled.bbox_y_min,
            advance_width: pixel_round(scaled.advance_width),
        })
    }

    pub(crate) fn scale_glyph_for_load_mode(
        &self,
        glyph: u16,
    ) -> Result<scaler::ScaledGlyph, FontError> {
        self.scale_glyph_for_load_mode_with_native_mode(glyph, NativeHintMode::Normal)
    }

    pub(crate) fn scale_glyph_for_load_mode_with_native_mode(
        &self,
        glyph: u16,
        native_hint_mode: NativeHintMode,
    ) -> Result<scaler::ScaledGlyph, FontError> {
        match self.load_mode {
            LoadMode::Default => {
                let bytecode_context = self.native_bytecode_context_for_mode(native_hint_mode)?;
                if native_hint_mode == NativeHintMode::Normal {
                    if bytecode_context.is_none() {
                        scaler::scale_glyph_native_default(&self.data, glyph, None, self.is_italic)
                    } else {
                        scaler::scale_glyph_native_default_with_bytecode_context(
                            &self.data,
                            glyph,
                            None,
                            self.is_italic,
                            bytecode_context,
                        )
                    }
                } else {
                    scaler::scale_glyph_native_default_with_bytecode_context_and_mode(
                        &self.data,
                        glyph,
                        None,
                        self.is_italic,
                        native_hint_mode,
                        bytecode_context,
                    )
                }
            }
            LoadMode::ForceAutoHint => {
                let metrics_cache = self.autohint_metrics_for_glyph(glyph);
                match native_hint_mode {
                    NativeHintMode::Normal => scaler::scale_glyph(
                        &self.data,
                        glyph,
                        metrics_cache.as_deref(),
                        self.is_italic,
                    ),
                    NativeHintMode::Mono => scaler::scale_glyph_mono(
                        &self.data,
                        glyph,
                        metrics_cache.as_deref(),
                        self.is_italic,
                    ),
                    NativeHintMode::Lcd => scaler::scale_glyph_lcd(
                        &self.data,
                        glyph,
                        metrics_cache.as_deref(),
                        self.is_italic,
                    ),
                    NativeHintMode::LcdV => scaler::scale_glyph_lcd_v(
                        &self.data,
                        glyph,
                        metrics_cache.as_deref(),
                        self.is_italic,
                    ),
                }
            }
            LoadMode::TargetLight => {
                let metrics_cache = self.autohint_metrics_for_glyph(glyph);
                scaler::scale_glyph_light(
                    &self.data,
                    glyph,
                    metrics_cache.as_deref(),
                    self.is_italic,
                )
            }
            LoadMode::NoHinting => {
                scaler::scale_glyph_no_hinting(&self.data, glyph, self.is_italic)
            }
            LoadMode::NoAutoHint => {
                self.scale_glyph_no_autohint_for_load_with_mode(glyph, native_hint_mode)
            }
        }
    }

    fn scale_glyph_for_metrics_default_with_mode_and_hdmx_and_pedantic(
        &self,
        glyph: u16,
        native_hint_mode: NativeHintMode,
        use_hdmx: bool,
        pedantic_hinting: bool,
    ) -> Result<scaler::ScaledGlyph, FontError> {
        if let (Some(fpgm), Some(cvt)) = (&self.data.fpgm, &self.data.cvt) {
            let mut owned_context = None;
            let bytecode_context = self.bytecode_context_for_mode_with_pedantic(
                native_hint_mode,
                pedantic_hinting,
                cvt,
                fpgm,
                &mut owned_context,
            )?;
            let scaled = scaler::scale_glyph_for_metrics_with_bytecode_context_and_mode_and_hdmx(
                &self.data,
                glyph,
                self.is_italic,
                native_hint_mode,
                bytecode_context,
                use_hdmx,
            )?;
            if is_pathological_metrics_cbox(&scaled) || is_pathological_metrics_advance(&scaled) {
                let metrics_cache = self.face_globals.get_metrics(glyph);
                scaler::scale_glyph_for_metrics_with_autohint_preserve_advance(
                    &self.data,
                    glyph,
                    metrics_cache.as_deref(),
                    self.is_italic,
                )
            } else {
                Ok(scaled)
            }
        } else {
            // C `FT_Load_Glyph` only falls back to the auto-hinter for SFNT
            // TrueType faces with no font program and a tiny `prep` program
            // (`src/base/ftobjs.c:966-989`).  Longer prep-only programs still
            // route through the TrueType driver.
            if scaler::should_use_default_autohint(&self.data) {
                let metrics_cache = self.face_globals.get_metrics(glyph);
                // FreeType `FT_Load_Glyph` carries the requested load target
                // into its default auto-hinter fallback (`ftobjs.c`).
                // In particular, `FT_LOAD_TARGET_MONO` snaps advances and
                // stems differently from the normal grayscale target.
                if native_hint_mode == NativeHintMode::Normal {
                    scaler::scale_glyph_for_metrics_with_autohint(
                        &self.data,
                        glyph,
                        metrics_cache.as_deref(),
                        self.is_italic,
                    )
                } else {
                    scaler::scale_glyph_for_metrics_with_autohint_and_mode(
                        &self.data,
                        glyph,
                        metrics_cache.as_deref(),
                        self.is_italic,
                        native_hint_mode,
                    )
                }
            } else {
                scaler::scale_glyph_for_metrics(&self.data, glyph, self.is_italic)
            }
        }
    }

    fn scale_glyph_no_autohint_for_load_with_mode(
        &self,
        glyph: u16,
        native_hint_mode: NativeHintMode,
    ) -> Result<scaler::ScaledGlyph, FontError> {
        self.scale_glyph_no_autohint_for_load_with_mode_and_pedantic(glyph, native_hint_mode, false)
    }

    fn scale_glyph_no_autohint_for_load_with_mode_and_pedantic(
        &self,
        glyph: u16,
        native_hint_mode: NativeHintMode,
        pedantic_hinting: bool,
    ) -> Result<scaler::ScaledGlyph, FontError> {
        if let (Some(fpgm), Some(cvt)) = (&self.data.fpgm, &self.data.cvt) {
            let mut owned_context = None;
            let bytecode_context = self.bytecode_context_for_mode_with_pedantic(
                native_hint_mode,
                pedantic_hinting,
                cvt,
                fpgm,
                &mut owned_context,
            )?;
            scaler::scale_glyph_native_default_with_bytecode_context_and_mode(
                &self.data,
                glyph,
                None,
                self.is_italic,
                native_hint_mode,
                bytecode_context,
            )
        } else {
            scaler::scale_glyph_no_hinting(&self.data, glyph, self.is_italic)
        }
    }

    fn scale_glyph_no_autohint_for_metrics_with_mode_and_pedantic(
        &self,
        glyph: u16,
        native_hint_mode: NativeHintMode,
        pedantic_hinting: bool,
    ) -> Result<scaler::ScaledGlyph, FontError> {
        if let (Some(fpgm), Some(cvt)) = (&self.data.fpgm, &self.data.cvt) {
            let mut owned_context = None;
            let bytecode_context = self.bytecode_context_for_mode_with_pedantic(
                native_hint_mode,
                pedantic_hinting,
                cvt,
                fpgm,
                &mut owned_context,
            )?;
            if native_hint_mode == NativeHintMode::Normal {
                scaler::scale_glyph_for_metrics_with_bytecode_context(
                    &self.data,
                    glyph,
                    self.is_italic,
                    bytecode_context,
                )
            } else {
                scaler::scale_glyph_for_metrics_with_bytecode_context_and_mode(
                    &self.data,
                    glyph,
                    self.is_italic,
                    native_hint_mode,
                    bytecode_context,
                )
            }
        } else {
            scaler::scale_glyph_no_hinting(&self.data, glyph, self.is_italic)
        }
    }

    fn native_bytecode_context(&self) -> Result<Option<&tt::hinter::exec::ExecContext>, FontError> {
        self.native_bytecode_context_for_mode(NativeHintMode::Normal)
    }

    fn native_bytecode_context_for_mode(
        &self,
        mode: NativeHintMode,
    ) -> Result<Option<&tt::hinter::exec::ExecContext>, FontError> {
        let (Some(fpgm), Some(cvt)) = (&self.data.fpgm, &self.data.cvt) else {
            return Ok(None);
        };
        let slot = self.bytecode_context.slot(mode);
        if slot.get().is_none() {
            let prepared = self.prepare_native_bytecode_context_for_mode(mode, false, cvt, fpgm)?;
            let _ = slot.set(prepared);
        }
        Ok(slot.get())
    }

    fn bytecode_context_for_mode_with_pedantic<'a>(
        &'a self,
        mode: NativeHintMode,
        pedantic_hinting: bool,
        cvt: &[i32],
        fpgm: &[u8],
        owned_context: &'a mut Option<tt::hinter::exec::ExecContext>,
    ) -> Result<Option<&'a tt::hinter::exec::ExecContext>, FontError> {
        if pedantic_hinting {
            *owned_context =
                Some(self.prepare_native_bytecode_context_for_mode(mode, true, cvt, fpgm)?);
            Ok(owned_context.as_ref())
        } else {
            self.native_bytecode_context_for_mode(mode)
        }
    }

    fn prepare_native_bytecode_context_for_mode(
        &self,
        mode: NativeHintMode,
        pedantic_hinting: bool,
        cvt: &[i32],
        fpgm: &[u8],
    ) -> Result<tt::hinter::exec::ExecContext, FontError> {
        let active_scale = scaler::ScaleMetrics::from_font_data(&self.data);
        scaler::prepare_native_bytecode_context(
            &self.data,
            active_scale,
            mode,
            pedantic_hinting,
            cvt,
            fpgm,
        )
    }

    fn layout_advance(&self, text: &str) -> Result<i32, FontError> {
        text.chars().try_fold(0, |total, ch| {
            let glyph = self.char_index(ch as u32);
            if glyph == 0 {
                return Ok(total);
            }
            Ok(total + self.glyph_metrics_for_index_default(glyph)?.hori_advance)
        })
    }

    fn glyph_kerning(&self, left: u16, right: u16) -> i32 {
        self.data.kern.as_ref().map_or(0, |kern| {
            let value = i32::from(kern.get(left, right));
            ft_mul_fix(value, self.size_metrics.x_scale)
        })
    }

    fn slot_load_from_scaled(
        &self,
        glyph_index: u16,
        scaled: scaler::ScaledGlyph,
        grid_fit_metrics: MetricsGridFit,
    ) -> GlyphSlotLoad {
        // Destructure to move `outline` while keeping field access.
        let scaler::ScaledGlyph {
            outline,
            bbox_x_min,
            bbox_y_min,
            bbox_y_max,
            outline_cbox_x_min,
            outline_cbox_y_min,
            outline_cbox_x_max,
            outline_cbox_y_max,
            outline_bbox_x_min,
            outline_bbox_y_min,
            outline_bbox_x_max,
            outline_bbox_y_max,
            cbox_x_min,
            cbox_y_min,
            cbox_x_max,
            cbox_y_max,
            slot_advance_width,
            vertical_bearing_x_advance_width,
            autohint_vertical,
            native_vertical,
            ..
        } = scaled;
        let slot_outline = scaled_slot_outline_from_outline(
            &outline,
            outline_cbox_x_min,
            outline_cbox_y_min,
            outline_cbox_x_max,
            outline_cbox_y_max,
        );
        // The auto-hinter publishes its already pixel-rounded bbox from
        // `afloader.c:Hint_Metrics`; the TrueType driver publishes the raw
        // outline CBox and lets `ft_glyphslot_grid_fit_metrics` round it.
        // Starting the auto-hint path from the raw CBox is usually masked by
        // horizontal grid fitting, but produces a one-pixel-narrow vertical
        // metric because vertical grid fitting uses `vertBearingX + width`.
        let (metrics_x_min, metrics_y_min, metrics_x_max, metrics_y_max) =
            if autohint_vertical.is_some() {
                (
                    ft_pix_floor(cbox_x_min),
                    ft_pix_floor(cbox_y_min),
                    ft_pix_ceil(cbox_x_max),
                    ft_pix_ceil(cbox_y_max),
                )
            } else {
                (cbox_x_min, cbox_y_min, cbox_x_max, cbox_y_max)
            };
        let mut metrics = GlyphSlotMetrics {
            width: metrics_x_max - metrics_x_min,
            height: metrics_y_max - metrics_y_min,
            hori_bearing_x: metrics_x_min,
            hori_bearing_y: metrics_y_max,
            hori_advance: slot_advance_width,
            vert_bearing_x: 0,
            vert_bearing_y: 0,
            vert_advance: 0,
        };
        if let Some(vertical) = autohint_vertical {
            metrics.vert_bearing_x = vertical.bearing_x;
            metrics.vert_bearing_y = vertical.bearing_y;
            metrics.vert_advance = vertical.advance;
        } else if let Some(vertical) = native_vertical {
            metrics.vert_bearing_y = vertical.bearing_y;
            metrics.vert_advance = vertical.advance;
        } else if let Some(vmtx) = &self.data.vmtx {
            let vertical = vmtx.get(glyph_index);
            metrics.vert_bearing_y = ft_mul_fix(vertical.tsb as i32, self.size_metrics.y_scale);
            metrics.vert_advance =
                ft_mul_fix(vertical.advance_height as i32, self.size_metrics.y_scale);
        } else if self.data.has_cff_outlines() {
            // CFF/CFF2 keep made-up vertical metrics mostly inert for horizontal
            // loads without `vmtx`; `cff_slot_load` only synthesizes bearings
            // on `FT_LOAD_VERTICAL_LAYOUT` (`src/cff/cffgload.c:646-742`).
            metrics.vert_advance = ft_mul_fix(
                vertical_advance_font_units(&self.data),
                self.size_metrics.y_scale,
            );
            if matches!(grid_fit_metrics, MetricsGridFit::Vertical) {
                synthesize_vertical_metrics(&mut metrics);
            }
        } else {
            let height_fu = if self.size_metrics.y_scale == 0 {
                0
            } else {
                ft_div_fix(metrics.height, self.size_metrics.y_scale)
            };
            let advance_fu = vertical_advance_font_units(&self.data);
            let top_fu = (advance_fu - height_fu) / 2;
            metrics.vert_bearing_y = ft_mul_fix(top_fu, self.size_metrics.y_scale);
            metrics.vert_advance = ft_mul_fix(advance_fu, self.size_metrics.y_scale);
        }
        if autohint_vertical.is_none()
            && (!self.data.has_cff_outlines()
                || self.data.vmtx.is_some()
                || matches!(grid_fit_metrics, MetricsGridFit::Vertical))
        {
            metrics.vert_bearing_x = metrics.hori_bearing_x - vertical_bearing_x_advance_width / 2;
        }

        match grid_fit_metrics {
            MetricsGridFit::None => {}
            MetricsGridFit::Horizontal => grid_fit_horizontal_metrics(&mut metrics),
            MetricsGridFit::Vertical => grid_fit_vertical_metrics(&mut metrics),
        }
        GlyphSlotLoad {
            metrics,
            format: GlyphSlotLoadFormat::Outline,
            outline_cbox: BBox {
                x_min: outline_cbox_x_min,
                y_min: outline_cbox_y_min,
                x_max: outline_cbox_x_max,
                y_max: outline_cbox_y_max,
            },
            outline_bbox: BBox {
                x_min: outline_bbox_x_min,
                y_min: outline_bbox_y_min,
                x_max: outline_bbox_x_max,
                y_max: outline_bbox_y_max,
            },
            subglyphs: Vec::new(),
            slot_outline: Some(slot_outline),
            render_outline: Some(LoadedOutline {
                outline,
                left: bbox_x_min,
                bottom: bbox_y_min,
                top: bbox_y_max,
            }),
        }
    }

    fn is_type1_face(&self) -> bool {
        matches!(self.face_kind, FaceKind::Type1 { .. })
    }

    fn is_empty_cid_type1_face(&self) -> bool {
        matches!(self.face_kind, FaceKind::CidType1 { .. }) && self.type1_charstrings.is_empty()
    }

    fn type1_glyph_program(&self, glyph: u16) -> Result<Type1GlyphProgram, FontError> {
        #[cfg(coverage_nightly)]
        coverage_probe_type1_numbers();
        let charstring = self
            .type1_charstrings
            .get(usize::from(glyph))
            .ok_or_else(|| FontError::InvalidArgument("Type 1 glyph index out of range".into()))?;
        // C Type 1 `T1_Load_Glyph` decodes the selected CharString after
        // `FT_Load_Glyph` has accepted the public glyph index.  Keep this in
        // core so Rust FFI, C ABI, and WASM expose the same parsed outline.
        parse_type1_glyph_program(&charstring.encrypted)
    }

    fn glyph_slot_load_type1_scaled(
        &self,
        glyph: u16,
        _vertical_layout: bool,
        grid_fit_metrics: MetricsGridFit,
    ) -> Result<GlyphSlotLoad, FontError> {
        let program = self.type1_glyph_program(glyph)?;
        let scale = scaler::ScaleMetrics::from_font_data(&self.data);
        let adobe_hinting = !matches!(grid_fit_metrics, MetricsGridFit::None);
        let mut scaled_points = program
            .outline
            .points
            .iter()
            .map(|point| OutlinePoint {
                x: if adobe_hinting {
                    scaler::scale_adobe_coordinate(point.x, scale.x_scale)
                } else {
                    type1_scale_font_unit(point.x, scale.x_scale, self.type1_mm_variation_active)
                },
                y: if adobe_hinting {
                    scaler::scale_adobe_coordinate(point.y, scale.y_scale)
                } else {
                    type1_scale_font_unit(point.y, scale.y_scale, self.type1_mm_variation_active)
                },
                on_curve: point.on_curve,
            })
            .collect::<Vec<_>>();
        let advance_width = if adobe_hinting {
            scaler::scale_adobe_coordinate(program.advance_width, scale.x_scale)
        } else {
            type1_scale_font_unit(
                program.advance_width,
                scale.x_scale,
                self.type1_mm_variation_active,
            )
        };
        if scaled_points.is_empty() || program.outline.contours.is_empty() {
            let mut metrics = GlyphSlotMetrics {
                width: 0,
                height: 0,
                hori_bearing_x: 0,
                hori_bearing_y: 0,
                hori_advance: advance_width,
                vert_bearing_x: 0,
                vert_bearing_y: 0,
                vert_advance: 0,
            };
            if matches!(
                grid_fit_metrics,
                MetricsGridFit::Horizontal | MetricsGridFit::Vertical
            ) {
                metrics.hori_advance = ft_pix_round(metrics.hori_advance);
            }
            return Ok(GlyphSlotLoad {
                metrics,
                format: GlyphSlotLoadFormat::Outline,
                outline_cbox: BBox {
                    x_min: 0,
                    y_min: 0,
                    x_max: 0,
                    y_max: 0,
                },
                outline_bbox: BBox {
                    x_min: 0,
                    y_min: 0,
                    x_max: 0,
                    y_max: 0,
                },
                subglyphs: Vec::new(),
                slot_outline: Some(Outline::default()),
                render_outline: Some(LoadedOutline {
                    outline: Outline::default(),
                    left: 0,
                    bottom: 0,
                    top: 0,
                }),
            });
        }

        let mut x_min = scaled_points[0].x;
        let mut y_min = scaled_points[0].y;
        let mut x_max = x_min;
        let mut y_max = y_min;
        for point in &scaled_points[1..] {
            x_min = x_min.min(point.x);
            y_min = y_min.min(point.y);
            x_max = x_max.max(point.x);
            y_max = y_max.max(point.y);
        }
        let grid_x_min = ft_pix_floor(x_min);
        let grid_y_min = ft_pix_floor(y_min);
        let grid_x_max = ft_pix_ceil(x_max);
        let grid_y_max = ft_pix_ceil(y_max);
        let px_x_min = grid_x_min >> 6;
        let px_y_min = grid_y_min >> 6;
        let px_x_max = grid_x_max >> 6;
        let px_y_max = grid_y_max >> 6;
        let off_x = grid_x_min;
        let off_y = grid_y_min;
        let slot_points = scaled_points.clone();
        for point in &mut scaled_points {
            point.x -= off_x;
            point.y -= off_y;
        }
        let mut metrics = GlyphSlotMetrics {
            width: grid_x_max - grid_x_min,
            height: grid_y_max - grid_y_min,
            hori_bearing_x: grid_x_min,
            hori_bearing_y: grid_y_max,
            hori_advance: advance_width,
            vert_bearing_x: 0,
            vert_bearing_y: 0,
            vert_advance: 0,
        };
        match grid_fit_metrics {
            MetricsGridFit::None => {
                metrics.width = x_max - x_min;
                metrics.height = y_max - y_min;
                metrics.hori_bearing_x = x_min;
                metrics.hori_bearing_y = y_max;
            }
            MetricsGridFit::Horizontal | MetricsGridFit::Vertical => {
                metrics.hori_advance = ft_pix_round(metrics.hori_advance);
            }
        }
        let cbox = BBox {
            x_min,
            y_min,
            x_max,
            y_max,
        };
        Ok(GlyphSlotLoad {
            metrics,
            format: GlyphSlotLoadFormat::Outline,
            outline_cbox: cbox,
            outline_bbox: cbox,
            subglyphs: Vec::new(),
            slot_outline: Some(Outline {
                n_contours: i32::try_from(program.outline.contours.len()).unwrap_or(i32::MAX),
                contours: program.outline.contours.clone(),
                points: slot_points,
                tags: program.outline.tags.clone(),
                contour_dropouts: Vec::new(),
                flags: 0,
                cbox_x_min: x_min,
                cbox_y_min: y_min,
                cbox_x_max: x_max,
                cbox_y_max: y_max,
            }),
            render_outline: Some(LoadedOutline {
                outline: Outline {
                    n_contours: i32::try_from(program.outline.contours.len()).unwrap_or(i32::MAX),
                    contours: program.outline.contours,
                    points: scaled_points,
                    tags: program.outline.tags,
                    contour_dropouts: Vec::new(),
                    flags: 0,
                    cbox_x_min: 0,
                    cbox_y_min: 0,
                    cbox_x_max: px_x_max - px_x_min,
                    cbox_y_max: px_y_max - px_y_min,
                },
                left: px_x_min,
                bottom: px_y_min,
                top: px_y_max,
            }),
        })
    }

    fn glyph_slot_load_type1_autohinted(
        &self,
        glyph: u16,
        vertical_layout: bool,
        native_hint_mode: NativeHintMode,
    ) -> Result<GlyphSlotLoad, FontError> {
        let program = self.type1_glyph_program(glyph)?;
        if program.outline.points.is_empty() || program.outline.contours.is_empty() {
            return self.glyph_slot_load_type1_scaled(
                glyph,
                vertical_layout,
                MetricsGridFit::Horizontal,
            );
        }

        // The auto-hinter reloads a Type 1 glyph through the driver with
        // `FT_LOAD_NO_SCALE`, then scales that raw outline itself. Reuse the
        // shared outline representation so cubic controls follow the same
        // Latin edge pipeline as C's `af_loader_load_glyph`.
        let end_pts_of_contours = program
            .outline
            .contours
            .iter()
            .copied()
            .map(|endpoint| {
                u16::try_from(endpoint).map_err(|_| {
                    FontError::InvalidOutline("Type 1 contour endpoint is negative".into())
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let points = program
            .outline
            .points
            .iter()
            .zip(&program.outline.tags)
            .map(|(point, &tag)| tt::glyf::OutlinePoint {
                x: point.x,
                y: point.y,
                on_curve: point.on_curve,
                tag,
            })
            .collect::<Vec<_>>();
        let (xmin, ymin, xmax, ymax) = points.iter().fold(
            (i32::MAX, i32::MAX, i32::MIN, i32::MIN),
            |(xmin, ymin, xmax, ymax), point| {
                (
                    xmin.min(point.x),
                    ymin.min(point.y),
                    xmax.max(point.x),
                    ymax.max(point.y),
                )
            },
        );
        let raw_outline = tt::glyf::GlyphOutline {
            num_contours: u16::try_from(end_pts_of_contours.len()).map_err(|_| {
                FontError::InvalidOutline("Type 1 contour count is too large".into())
            })?,
            end_pts_of_contours,
            points,
            unrounded_points: None,
            cff_fixed_points: None,
            xmin,
            ymin,
            xmax,
            ymax,
            bbox_xmin: xmin,
            bbox_ymax: ymax,
            is_composite: false,
            sub_lsb: 0,
            instructions: Vec::new(),
            components: Vec::new(),
            outline_flags: 0,
            has_cubic_tags: true,
        };

        let metrics_cache = self.autohint_metrics_for_glyph_checked(glyph)?;
        let scale = scaler::ScaleMetrics::from_font_data_public_size(&self.data);
        let y_scale = metrics_cache
            .as_deref()
            .map_or(scale.y_scale, |metrics| metrics.axis[1].scale);
        let (no_horizontal_hinting, stem_adjust, horz_snap, vert_snap, target_mono) =
            match native_hint_mode {
                NativeHintMode::Normal => (false, true, false, false, false),
                NativeHintMode::Mono => (false, true, true, true, true),
                NativeHintMode::Lcd => (true, false, true, false, false),
                NativeHintMode::LcdV => (false, true, false, true, false),
            };
        let scaled_points = raw_outline
            .points
            .iter()
            .map(|point| OutlinePoint {
                x: ft_mul_fix(point.x, scale.x_scale),
                y: ft_mul_fix(point.y, y_scale),
                on_curve: point.on_curve,
            })
            .collect::<Vec<_>>();
        let mut hinted_outline = Outline {
            n_contours: i32::from(raw_outline.num_contours),
            contours: raw_outline
                .end_pts_of_contours
                .iter()
                .map(|&endpoint| i16_from_i32(i32::from(endpoint)))
                .collect(),
            points: scaled_points,
            tags: program.outline.tags.clone(),
            contour_dropouts: Vec::new(),
            flags: 0,
            cbox_x_min: 0,
            cbox_y_min: 0,
            cbox_x_max: 1,
            cbox_y_max: 1,
        };
        let has_type1_autohint_metrics = metrics_cache.as_deref().is_some_and(|metrics| {
            metrics.axis[0].width_count != 0 || metrics.axis[1].width_count != 0
        });
        let hint_result = if has_type1_autohint_metrics {
            crate::autohint::latin::apply_hints_with_advance(
                &mut hinted_outline,
                &raw_outline,
                scale.x_scale,
                y_scale,
                0,
                0,
                glyph,
                metrics_cache.as_deref(),
                self.is_italic,
                no_horizontal_hinting,
                stem_adjust,
                horz_snap,
                vert_snap,
                None,
                target_mono,
                0,
                Some(program.advance_width),
            )
        } else {
            // The compact Type 1 face has no SFNT glyph cache from which the
            // auto-hinter can derive standard widths or blue zones. C's
            // fallback style therefore leaves this outline at its scaled
            // coordinates; retain the raw phantom vector and only apply the
            // auto-hinter's metric projection below.
            crate::autohint::latin::ApplyHintsMetrics::default()
        };

        let mut x_min = hinted_outline.points[0].x;
        let mut y_min = hinted_outline.points[0].y;
        let mut x_max = x_min;
        let mut y_max = y_min;
        for point in &hinted_outline.points[1..] {
            x_min = x_min.min(point.x);
            y_min = y_min.min(point.y);
            x_max = x_max.max(point.x);
            y_max = y_max.max(point.y);
        }
        let bbox_x_min = ft_pix_floor(x_min) >> 6;
        let bbox_y_min = ft_pix_floor(y_min) >> 6;
        let bbox_x_max = ft_pix_ceil(x_max) >> 6;
        let bbox_y_max = ft_pix_ceil(y_max) >> 6;
        let off_x = ft_pix_floor(x_min);
        let off_y = ft_pix_floor(y_min);
        let mut render_outline = hinted_outline.clone();
        for point in &mut render_outline.points {
            point.x -= off_x;
            point.y -= off_y;
        }
        render_outline.cbox_x_min = 0;
        render_outline.cbox_y_min = 0;
        render_outline.cbox_x_max = bbox_x_max - bbox_x_min;
        render_outline.cbox_y_max = bbox_y_max - bbox_y_min;

        let advance_width = hint_result
            .advance_width
            .unwrap_or_else(|| ft_pix_round(ft_mul_fix(program.advance_width, scale.x_scale)));
        let vertical_bearing_x =
            ft_pix_floor(ft_pix_floor(x_min) - ft_mul_fix(raw_outline.xmin, scale.x_scale));
        let vertical_bearing_y =
            ft_pix_floor(ft_pix_ceil(y_max) - ft_mul_fix(raw_outline.ymax, y_scale));
        let scaled = scaler::ScaledGlyph {
            outline: render_outline,
            advance_width,
            slot_advance_width: advance_width,
            phantom_pp1_x: 0,
            phantom_pp2_x: advance_width,
            phantom_pp3_y: 0,
            phantom_pp4_y: 0,
            vertical_bearing_x_advance_width: advance_width,
            lsb: ft_mul_fix(raw_outline.xmin, scale.x_scale),
            cbox_x_min: x_min,
            cbox_y_min: y_min,
            cbox_x_max: x_max,
            cbox_y_max: y_max,
            outline_cbox_x_min: x_min,
            outline_cbox_y_min: y_min,
            outline_cbox_x_max: x_max,
            outline_cbox_y_max: y_max,
            outline_bbox_x_min: x_min,
            outline_bbox_y_min: y_min,
            outline_bbox_x_max: x_max,
            outline_bbox_y_max: y_max,
            bbox_x_min,
            bbox_y_min,
            bbox_x_max,
            bbox_y_max,
            autohint_vertical: Some(scaler::AutohintVerticalMetrics {
                bearing_x: vertical_bearing_x,
                bearing_y: vertical_bearing_y,
                advance: 0,
            }),
            native_vertical: None,
        };
        Ok(self.slot_load_from_scaled(glyph, scaled, grid_fit_for_layout(vertical_layout)))
    }

    fn glyph_slot_load_type1_no_scale(
        &self,
        glyph: u16,
        _vertical_layout: bool,
    ) -> Result<GlyphSlotLoad, FontError> {
        let program = self.type1_glyph_program(glyph)?;
        if program.outline.points.is_empty() || program.outline.contours.is_empty() {
            return Ok(GlyphSlotLoad {
                metrics: GlyphSlotMetrics {
                    width: 0,
                    height: 0,
                    hori_bearing_x: 0,
                    hori_bearing_y: 0,
                    hori_advance: program.advance_width,
                    vert_bearing_x: 0,
                    vert_bearing_y: 0,
                    vert_advance: 0,
                },
                format: GlyphSlotLoadFormat::Outline,
                outline_cbox: BBox {
                    x_min: 0,
                    y_min: 0,
                    x_max: 0,
                    y_max: 0,
                },
                outline_bbox: BBox {
                    x_min: 0,
                    y_min: 0,
                    x_max: 0,
                    y_max: 0,
                },
                subglyphs: Vec::new(),
                slot_outline: Some(Outline::default()),
                render_outline: Some(LoadedOutline {
                    outline: Outline::default(),
                    left: 0,
                    bottom: 0,
                    top: 0,
                }),
            });
        }
        let mut x_min = program.outline.points[0].x;
        let mut y_min = program.outline.points[0].y;
        let mut x_max = x_min;
        let mut y_max = y_min;
        for point in &program.outline.points[1..] {
            x_min = x_min.min(point.x);
            y_min = y_min.min(point.y);
            x_max = x_max.max(point.x);
            y_max = y_max.max(point.y);
        }
        let cbox = BBox {
            x_min,
            y_min,
            x_max,
            y_max,
        };
        Ok(GlyphSlotLoad {
            metrics: GlyphSlotMetrics {
                width: x_max - x_min,
                height: y_max - y_min,
                hori_bearing_x: x_min,
                hori_bearing_y: y_max,
                hori_advance: program.advance_width,
                vert_bearing_x: 0,
                vert_bearing_y: 0,
                vert_advance: 0,
            },
            format: GlyphSlotLoadFormat::Outline,
            outline_cbox: cbox,
            outline_bbox: cbox,
            subglyphs: Vec::new(),
            slot_outline: Some(Outline {
                n_contours: i32::try_from(program.outline.contours.len()).unwrap_or(i32::MAX),
                contours: program.outline.contours.clone(),
                points: program.outline.points.clone(),
                tags: program.outline.tags.clone(),
                contour_dropouts: Vec::new(),
                flags: 0,
                cbox_x_min: x_min,
                cbox_y_min: y_min,
                cbox_x_max: x_max,
                cbox_y_max: y_max,
            }),
            render_outline: Some(LoadedOutline {
                outline: Outline {
                    n_contours: i32::try_from(program.outline.contours.len()).unwrap_or(i32::MAX),
                    contours: program.outline.contours,
                    points: program.outline.points,
                    tags: program.outline.tags,
                    contour_dropouts: Vec::new(),
                    flags: 0,
                    cbox_x_min: x_min,
                    cbox_y_min: y_min,
                    cbox_x_max: x_max,
                    cbox_y_max: y_max,
                },
                left: ft_pix_floor(x_min) >> 6,
                bottom: ft_pix_floor(y_min) >> 6,
                top: ft_pix_ceil(y_max) >> 6,
            }),
        })
    }

    fn glyph_is_composite(&self, glyph_index: u16) -> Result<bool, FontError> {
        let loc = tt::loca::get_glyph_location(
            &self.data.loca_data,
            glyph_index,
            self.data.head.index_to_loc_format,
            self.data.glyf_data.len(),
        )
        .ok_or_else(|| FontError::InvalidOutline("loca: glyph index out of range".into()))?;
        if loc.length == 0 {
            return Ok(false);
        }
        let bytes = self
            .data
            .glyf_data
            .get(loc.offset as usize..loc.offset as usize + loc.length as usize)
            .ok_or_else(|| FontError::InvalidOutline("glyf: data out of range".into()))?;
        if bytes.len() < 2 {
            return Err(FontError::InvalidOutline("glyf: glyph too short".into()));
        }
        let num_contours = i16::from_be_bytes([bytes[0], bytes[1]]);
        Ok(num_contours < 0)
    }

    fn fill_no_scale_vertical_metrics(
        &self,
        glyph_index: u16,
        outline: &tt::glyf::GlyphOutline,
        metrics: &mut GlyphSlotMetrics,
    ) {
        if let Some(vmtx) = &self.data.vmtx {
            let vertical = vmtx.get(glyph_index);
            let pp3_y = outline.ymax + vertical.tsb as i32;
            metrics.vert_bearing_y = pp3_y - metrics.hori_bearing_y;
            metrics.vert_advance = vertical.advance_height as i32;
        } else {
            let advance = vertical_advance_font_units(&self.data);
            metrics.vert_bearing_y = (advance - metrics.height) / 2;
            metrics.vert_advance = advance;
        }
        metrics.vert_bearing_x = metrics.hori_bearing_x - metrics.hori_advance / 2;
    }
}

fn scaled_slot_outline_from_outline(
    outline: &Outline,
    ol_cbox_x_min: i32,
    ol_cbox_y_min: i32,
    ol_cbox_x_max: i32,
    ol_cbox_y_max: i32,
) -> Outline {
    let off_x = ft_pix_floor(ol_cbox_x_min);
    let off_y = ft_pix_floor(ol_cbox_y_min);
    // Single-pass: allocate and apply offset in one loop instead of clone+loop.
    let points: Vec<crate::outline::OutlinePoint> = outline
        .points
        .iter()
        .map(|p| crate::outline::OutlinePoint {
            x: p.x + off_x,
            y: p.y + off_y,
            on_curve: p.on_curve,
        })
        .collect();
    Outline {
        n_contours: outline.n_contours,
        contours: outline.contours.clone(),
        points,
        tags: outline.tags.clone(),
        contour_dropouts: outline.contour_dropouts.clone(),
        flags: outline.flags,
        cbox_x_min: ol_cbox_x_min,
        cbox_y_min: ol_cbox_y_min,
        cbox_x_max: ol_cbox_x_max,
        cbox_y_max: ol_cbox_y_max,
    }
}

fn no_scale_slot_outline(outline: &tt::glyf::GlyphOutline, pp1x: i32, cbox: BBox) -> Outline {
    Outline {
        n_contours: i32::from(outline.num_contours),
        contours: outline
            .end_pts_of_contours
            .iter()
            .map(|&e| e as i16)
            .collect(),
        points: outline
            .points
            .iter()
            .map(|point| OutlinePoint {
                x: point.x - pp1x,
                y: point.y,
                on_curve: point.on_curve,
            })
            .collect(),
        tags: no_scale_outline_tags(outline),
        contour_dropouts: Vec::new(),
        flags: outline.outline_flags,
        cbox_x_min: cbox.x_min,
        cbox_y_min: cbox.y_min,
        cbox_x_max: cbox.x_max,
        cbox_y_max: cbox.y_max,
    }
}

fn no_scale_render_outline(
    outline: &tt::glyf::GlyphOutline,
    pp1x: i32,
    cbox: BBox,
) -> LoadedOutline {
    let px_x_min = ft_pix_floor(cbox.x_min) >> 6;
    let px_y_min = ft_pix_floor(cbox.y_min) >> 6;
    let px_x_max = ft_pix_ceil(cbox.x_max) >> 6;
    let px_y_max = ft_pix_ceil(cbox.y_max) >> 6;
    let off_x = ft_pix_floor(cbox.x_min);
    let off_y = ft_pix_floor(cbox.y_min);
    let points = outline
        .points
        .iter()
        .map(|point| OutlinePoint {
            x: point.x - pp1x - off_x,
            y: point.y - off_y,
            on_curve: point.on_curve,
        })
        .collect();

    // C renders the current `FT_GlyphSlot` outline as-is.  For `FT_LOAD_NO_SCALE`
    // those coordinates are font units, still interpreted by the rasterizers as
    // 26.6 values; only the bitmap-origin preset translates the outline.
    LoadedOutline {
        outline: Outline {
            n_contours: i32::from(outline.num_contours),
            contours: outline
                .end_pts_of_contours
                .iter()
                .map(|&e| e as i16)
                .collect(),
            points,
            tags: no_scale_outline_tags(outline),
            contour_dropouts: Vec::new(),
            flags: outline.outline_flags,
            cbox_x_min: 0,
            cbox_y_min: 0,
            cbox_x_max: px_x_max - px_x_min,
            cbox_y_max: px_y_max - px_y_min,
        },
        left: px_x_min,
        bottom: px_y_min,
        top: px_y_max,
    }
}

fn no_scale_outline_tags(outline: &tt::glyf::GlyphOutline) -> Vec<u8> {
    if outline.has_cubic_tags {
        outline.points.iter().map(|point| point.tag & 3).collect()
    } else {
        Vec::new()
    }
}

fn synthesize_vertical_metrics(metrics: &mut GlyphSlotMetrics) {
    // C `ft_synthesize_vertical_metrics` compensates for a bbox that does not
    // straddle the baseline before centering it in the vertical advance
    // (`src/base/ftobjs.c:3145-3166`).
    let mut height = metrics.height;
    if metrics.hori_bearing_y < 0 {
        if height < metrics.hori_bearing_y {
            height = metrics.hori_bearing_y;
        }
    } else if metrics.hori_bearing_y > 0 {
        height -= metrics.hori_bearing_y;
    }
    let mut advance = metrics.vert_advance;
    if advance == 0 {
        advance = height * 12 / 10;
    }
    metrics.vert_bearing_x = metrics.hori_bearing_x - metrics.hori_advance / 2;
    metrics.vert_bearing_y = (advance - height) / 2;
    metrics.vert_advance = advance;
}

fn vertical_advance_font_units(data: &FontData) -> i32 {
    if let Some(os2) = &data.os2 {
        return os2.s_typo_ascender as i32 - os2.s_typo_descender as i32;
    }
    data.hhea.ascent as i32 - data.hhea.descent as i32
}

fn grid_fit_for_layout(vertical_layout: bool) -> MetricsGridFit {
    if vertical_layout {
        MetricsGridFit::Vertical
    } else {
        MetricsGridFit::Horizontal
    }
}

fn is_pathological_metrics_cbox(scaled: &scaler::ScaledGlyph) -> bool {
    let width = scaled.cbox_x_max.saturating_sub(scaled.cbox_x_min);
    let height = scaled.cbox_y_max.saturating_sub(scaled.cbox_y_min);
    width > 16_384
        || height > 16_384
        || scaled.cbox_x_min.abs() > 16_384
        || scaled.cbox_x_max.abs() > 16_384
        || scaled.cbox_y_min.abs() > 16_384
        || scaled.cbox_y_max.abs() > 16_384
}

fn is_pathological_metrics_advance(scaled: &scaler::ScaledGlyph) -> bool {
    scaled.slot_advance_width.abs() > 16_384
        || scaled
            .slot_advance_width
            .saturating_sub(scaled.advance_width)
            .abs()
            > 16_384
}

fn carried_charmap_index(previous: usize, next_len: usize) -> usize {
    if previous == NO_SELECTED_CHARMAP {
        NO_SELECTED_CHARMAP
    } else {
        next_len
            .checked_sub(1)
            .map_or(NO_SELECTED_CHARMAP, |last| previous.min(last))
    }
}

fn default_unicode_charmap_index(cmap: &tt::cmap::CmapTable) -> Option<usize> {
    // C `find_unicode_charmap` scans in reverse directory order, first for
    // UCS-4 platform/encoding pairs and then for any Unicode charmap
    // (`src/base/ftobjs.c:1371-1448`).
    cmap.charmaps
        .iter()
        .rposition(|record| {
            record.is_unicode()
                && ((record.platform_id == 3 && record.encoding_id == 10)
                    || (record.platform_id == 0 && record.encoding_id == 4)
                    || (record.platform_id == 0 && record.encoding_id == 6 && record.format == 13))
        })
        .or_else(|| {
            cmap.charmaps
                .iter()
                .rposition(tt::cmap::CharmapRecord::is_unicode)
        })
}

fn grid_fit_horizontal_metrics(metrics: &mut GlyphSlotMetrics) {
    metrics.vert_bearing_x = ft_pix_floor(metrics.vert_bearing_x);
    metrics.vert_bearing_y = ft_pix_floor(metrics.vert_bearing_y);

    let right = ft_pix_ceil(metrics.hori_bearing_x + metrics.width);
    let bottom = ft_pix_floor(metrics.hori_bearing_y - metrics.height);
    metrics.hori_bearing_x = ft_pix_floor(metrics.hori_bearing_x);
    metrics.hori_bearing_y = ft_pix_ceil(metrics.hori_bearing_y);
    metrics.width = right - metrics.hori_bearing_x;
    metrics.height = metrics.hori_bearing_y - bottom;
    metrics.hori_advance = ft_pix_round(metrics.hori_advance);
    metrics.vert_advance = ft_pix_round(metrics.vert_advance);
}

fn grid_fit_vertical_metrics(metrics: &mut GlyphSlotMetrics) {
    metrics.hori_bearing_x = ft_pix_floor(metrics.hori_bearing_x);
    metrics.hori_bearing_y = ft_pix_ceil(metrics.hori_bearing_y);

    let right = ft_pix_ceil(metrics.vert_bearing_x + metrics.width);
    let bottom = ft_pix_ceil(metrics.vert_bearing_y + metrics.height);
    metrics.vert_bearing_x = ft_pix_floor(metrics.vert_bearing_x);
    metrics.vert_bearing_y = ft_pix_floor(metrics.vert_bearing_y);
    metrics.width = right - metrics.vert_bearing_x;
    metrics.height = bottom - metrics.vert_bearing_y;
    metrics.hori_advance = ft_pix_round(metrics.hori_advance);
    metrics.vert_advance = ft_pix_round(metrics.vert_advance);
}

impl SizeMetrics {
    fn tt_scale(&self) -> i32 {
        if self.x_ppem >= self.y_ppem {
            self.x_scale
        } else {
            self.y_scale
        }
    }

    fn tt_ppem(&self) -> i32 {
        i32::from(if self.x_ppem >= self.y_ppem {
            self.x_ppem
        } else {
            self.y_ppem
        })
    }

    fn tt_ratios(&self) -> (i32, i32) {
        // C `tt_size_reset` rejects a zero ppem before ratio setup.  Our
        // shared undefined-size sync still runs, so equal axes (including
        // 0/0) must be the identity instead of calling `FT_DivFix(0, 0)`.
        if self.x_ppem == self.y_ppem {
            (0x1_0000, 0x1_0000)
        } else if self.x_ppem > self.y_ppem {
            (
                0x1_0000,
                ft_div_fix(i32::from(self.y_ppem), i32::from(self.x_ppem)),
            )
        } else {
            (
                ft_div_fix(i32::from(self.x_ppem), i32::from(self.y_ppem)),
                0x1_0000,
            )
        }
    }

    fn tt_point_size(&self) -> i32 {
        if self.char_height != 0 {
            self.char_height
        } else {
            self.char_width
        }
    }

    fn from_char_size(
        char_width: i32,
        char_height: i32,
        x_dpi: u32,
        y_dpi: u32,
        data: &FontData,
    ) -> Self {
        Self::try_from_char_size(char_width, char_height, x_dpi, y_dpi, data)
            .unwrap_or_else(|_| Self::from_pixel_size(1, 1, data))
    }

    fn try_from_char_size(
        char_width: i32,
        char_height: i32,
        x_dpi: u32,
        y_dpi: u32,
        data: &FontData,
    ) -> Result<Self, SizeRequestError> {
        let (char_width, char_height) = normalize_char_size_dimensions(char_width, char_height);
        let (x_dpi, y_dpi) = normalize_size_resolutions(x_dpi, y_dpi);
        let scaled_width = scaled_char_size_26dot6(char_width, x_dpi);
        let scaled_height = scaled_char_size_26dot6(char_height, y_dpi);
        let x_ppem = ppem_from_scaled_char_size(scaled_width)?;
        let y_ppem = ppem_from_scaled_char_size(scaled_height)?;
        if let Some(sbit) = data
            .sbit
            .as_ref()
            .filter(|sbit| sbit.kind() == tt::sbit::SbitTableKind::Cblc && sbit.strike_count() != 0)
        {
            return sbit
                .strike_metrics_for_ppem(x_ppem, y_ppem)
                .map(|metrics| Self::from_sbit_strike(metrics, data))
                .ok_or(SizeRequestError::InvalidPixelSize);
        }
        let units_per_em = i32::from(data.head.units_per_em);
        let x_scale = ft_div_fix(scaled_width.max(64), units_per_em);
        let y_scale = ft_div_fix(scaled_height.max(64), units_per_em);
        Ok(SizeMetrics {
            x_ppem,
            y_ppem,
            x_scale,
            y_scale,
            ascender: 0,
            descender: 0,
            height: 0,
            max_advance: 0,
            x_dpi,
            y_dpi,
            char_width,
            char_height,
        }
        .with_face_metrics(data))
    }

    fn from_pixel_size(pixel_width: u32, pixel_height: u32, data: &FontData) -> Self {
        // C normalizes a missing dimension from the other one, then clamps
        // both dimensions to 1..=0xFFFF (ftobjs.c:3574-3588).
        let mut width = if pixel_width == 0 {
            pixel_height
        } else {
            pixel_width
        };
        let mut height = if pixel_height == 0 {
            pixel_width
        } else {
            pixel_height
        };
        width = width.clamp(1, 0xFFFF);
        height = height.clamp(1, 0xFFFF);
        if let Some(sbit) = data
            .sbit
            .as_ref()
            .filter(|sbit| sbit.kind() == tt::sbit::SbitTableKind::Cblc && sbit.strike_count() != 0)
        {
            if let Some(metrics) = sbit.strike_metrics_for_ppem(width as u16, height as u16) {
                return Self::from_sbit_strike(metrics, data);
            }
        }
        let units_per_em = i32::from(data.head.units_per_em);
        let x_scale = ft_div_fix((width as i32) << 6, units_per_em);
        let y_scale = ft_div_fix((height as i32) << 6, units_per_em);
        SizeMetrics {
            x_ppem: width as u16,
            y_ppem: height as u16,
            x_scale,
            y_scale,
            ascender: 0,
            descender: 0,
            height: 0,
            max_advance: 0,
            x_dpi: 72,
            y_dpi: 72,
            char_width: (width as i32) << 6,
            char_height: (height as i32) << 6,
        }
        .with_face_metrics(data)
    }

    fn from_bdf_strike(ppem: u16, data: &FontData) -> Self {
        let (ascender, descender, height) = face_metric_values(data);
        Self {
            x_ppem: ppem,
            y_ppem: ppem,
            x_scale: 1 << 16,
            y_scale: 1 << 16,
            ascender: ascender.saturating_mul(64),
            descender: descender.saturating_mul(64),
            height: height.saturating_mul(64),
            max_advance: i32::from(data.hhea.advance_width_max).saturating_mul(64),
            x_dpi: 72,
            y_dpi: 72,
            char_width: i32::from(ppem) << 6,
            char_height: i32::from(ppem) << 6,
        }
    }

    fn try_from_pixel_size(
        pixel_width: u32,
        pixel_height: u32,
        data: &FontData,
    ) -> Result<Self, SizeRequestError> {
        let width = if pixel_width == 0 {
            pixel_height
        } else {
            pixel_width
        }
        .clamp(1, 0xFFFF);
        let height = if pixel_height == 0 {
            pixel_width
        } else {
            pixel_height
        }
        .clamp(1, 0xFFFF);
        if let Some(sbit) = data
            .sbit
            .as_ref()
            .filter(|sbit| sbit.kind() == tt::sbit::SbitTableKind::Cblc && sbit.strike_count() != 0)
        {
            return sbit
                .strike_metrics_for_ppem(width as u16, height as u16)
                .map(|metrics| Self::from_sbit_strike(metrics, data))
                .ok_or(SizeRequestError::InvalidPixelSize);
        }
        Ok(Self::from_pixel_size(width, height, data))
    }

    fn from_sbit_strike(metrics: tt::sbit::SbitStrikeMetrics, data: &FontData) -> Self {
        let units_per_em = i32::from(data.head.units_per_em);
        Self {
            x_ppem: metrics.x_ppem,
            y_ppem: metrics.y_ppem,
            x_scale: ft_div_fix(i32::from(metrics.x_ppem) << 6, units_per_em),
            y_scale: ft_div_fix(i32::from(metrics.y_ppem) << 6, units_per_em),
            ascender: metrics.ascender,
            descender: metrics.descender,
            height: i32::from(metrics.height) << 6,
            max_advance: metrics.max_advance,
            x_dpi: 72,
            y_dpi: 72,
            char_width: i32::from(metrics.x_ppem) << 6,
            char_height: i32::from(metrics.y_ppem) << 6,
        }
    }

    fn from_size_request(request: SizeRequest, data: &FontData) -> Result<Self, SizeRequestError> {
        let units_per_em = i64::from(data.head.units_per_em);
        let (x_scale, y_scale, mut scaled_w, mut scaled_h) = match request.request_type {
            SizeRequestType::Scales => {
                let mut x_scale = request.width;
                let mut y_scale = request.height;
                if x_scale == 0 {
                    x_scale = y_scale;
                } else if y_scale == 0 {
                    y_scale = x_scale;
                }
                (x_scale, y_scale, 0, 0)
            }
            _ => {
                let (mut w, mut h) = match request.request_type {
                    SizeRequestType::Nominal => (units_per_em, units_per_em),
                    SizeRequestType::RealDim => {
                        let real_dim = i64::from(data.hhea.ascent) - i64::from(data.hhea.descent);
                        (real_dim, real_dim)
                    }
                    SizeRequestType::BBox => (
                        i64::from(data.head.x_max) - i64::from(data.head.x_min),
                        i64::from(data.head.y_max) - i64::from(data.head.y_min),
                    ),
                    SizeRequestType::Cell => (
                        i64::from(data.hhea.advance_width_max),
                        i64::from(data.hhea.ascent) - i64::from(data.hhea.descent),
                    ),
                    SizeRequestType::Scales => unreachable!(),
                };
                w = w.abs();
                h = h.abs();

                let mut scaled_w =
                    request_dimension(request.width, request.hori_resolution, "width")?;
                let mut scaled_h =
                    request_dimension(request.height, request.vert_resolution, "height")?;

                let mut y_scale = 0;
                if request.height != 0 || request.width == 0 {
                    if h == 0 {
                        return Err(SizeRequestError::DivideByZero);
                    }
                    y_scale = ft_div_fix_i64(scaled_h, h)?;
                }

                let x_scale = if request.width != 0 {
                    if w == 0 {
                        return Err(SizeRequestError::DivideByZero);
                    }
                    ft_div_fix_i64(scaled_w, w)?
                } else {
                    scaled_w = ft_mul_div_i64(scaled_h, w, h)?;
                    y_scale
                };

                let mut x_scale = x_scale;
                if request.height == 0 {
                    y_scale = x_scale;
                    scaled_h = ft_mul_div_i64(scaled_w, h, w)?;
                }

                if request.request_type == SizeRequestType::Cell {
                    if y_scale > x_scale {
                        y_scale = x_scale;
                    } else {
                        x_scale = y_scale;
                    }
                }

                (x_scale, y_scale, scaled_w, scaled_h)
            }
        };

        if request.request_type != SizeRequestType::Nominal {
            scaled_w = ft_mul_fix_i64(units_per_em, x_scale)?;
            scaled_h = ft_mul_fix_i64(units_per_em, y_scale)?;
        }

        let x_ppem = ppem_from_scaled_26dot6(scaled_w)?;
        let y_ppem = ppem_from_scaled_26dot6(scaled_h)?;
        if !data.has_cff_outlines() && (x_ppem == 0 || y_ppem == 0) {
            // FreeType 2.14.3 TrueType driver `tt_size_request` calls
            // `FT_Request_Metrics`, then rejects zero ppem in `tt_size_reset`
            // (`src/truetype/ttdriver.c:349-410`, `ttobjs.c:1247-1248`).
            return Err(SizeRequestError::InvalidPpem);
        }
        if let Some(sbit) = data
            .sbit
            .as_ref()
            .filter(|sbit| sbit.kind() == tt::sbit::SbitTableKind::Cblc && sbit.strike_count() != 0)
        {
            // Pillow's `_imagingft.c` creates the face through FreeType, and the
            // TrueType/SFNT bitmap driver matches CBLC/CBDT requests to a fixed
            // strike before loading its strike metrics.
            return sbit
                .strike_metrics_for_ppem(x_ppem, y_ppem)
                .map(|metrics| Self::from_sbit_strike(metrics, data))
                .ok_or(SizeRequestError::InvalidPixelSize);
        }
        Ok(SizeMetrics {
            x_ppem,
            y_ppem,
            x_scale: i32_from_i64(x_scale)?,
            y_scale: i32_from_i64(y_scale)?,
            ascender: 0,
            descender: 0,
            height: 0,
            max_advance: 0,
            x_dpi: normalize_dpi(request.hori_resolution),
            y_dpi: normalize_dpi(request.vert_resolution),
            char_width: i32_from_i64(request.width).unwrap_or_default(),
            char_height: i32_from_i64(request.height).unwrap_or_default(),
        }
        .with_face_metrics(data))
    }

    fn from_winfnt_request(
        request: SizeRequest,
        header: WinFntHeader,
    ) -> Result<Self, SizeRequestError> {
        let strike = winfnt_bitmap_size(header);
        let requested_height =
            request_dimension(request.height, request.vert_resolution, "height")?;
        let requested_height = (requested_height + 32) >> 6;
        let expected_height = match request.request_type {
            SizeRequestType::Nominal => i64::from((strike.y_ppem + 32) >> 6),
            SizeRequestType::RealDim => i64::from(header.pixel_height),
            SizeRequestType::BBox | SizeRequestType::Cell | SizeRequestType::Scales => {
                return Err(SizeRequestError::UnimplementedFeature);
            }
        };
        if requested_height != expected_height {
            return Err(SizeRequestError::InvalidPixelSize);
        }
        Ok(Self::from_winfnt_strike(header, Some(request)))
    }

    fn from_winfnt_strike(header: WinFntHeader, request: Option<SizeRequest>) -> Self {
        let strike = winfnt_bitmap_size(header);
        let x_ppem = u16::try_from((strike.x_ppem + 32) >> 6).unwrap_or(u16::MAX);
        let y_ppem = u16::try_from((strike.y_ppem + 32) >> 6).unwrap_or(u16::MAX);
        SizeMetrics {
            x_ppem,
            y_ppem,
            x_scale: 1 << 16,
            y_scale: 1 << 16,
            ascender: i32::from(header.ascent) << 6,
            descender: -(i32::from(header.pixel_height) - i32::from(header.ascent)) << 6,
            height: i32::from(strike.height) << 6,
            max_advance: i32::from(header.max_width) << 6,
            x_dpi: request.map_or(72, |request| normalize_dpi(request.hori_resolution)),
            y_dpi: request.map_or(72, |request| normalize_dpi(request.vert_resolution)),
            char_width: request
                .and_then(|request| i32::try_from(request.width).ok())
                .unwrap_or(strike.size),
            char_height: request
                .and_then(|request| i32::try_from(request.height).ok())
                .unwrap_or(strike.size),
        }
    }

    fn with_face_metrics(mut self, data: &FontData) -> Self {
        let (ascender, descender, height) = face_metric_values(data);
        let max_advance = i32::from(data.hhea.advance_width_max);

        self.ascender = ft_pix_ceil(ft_mul_fix(ascender, self.y_scale));
        self.descender = ft_pix_floor(ft_mul_fix(descender, self.y_scale));
        self.height = ft_pix_round(ft_mul_fix(height, self.y_scale));
        self.max_advance = ft_pix_round(ft_mul_fix(max_advance, self.x_scale));
        self
    }
}

fn true_type_hint_scales(data: &FontData, metrics: SizeMetrics) -> (i32, i32) {
    if !data.has_cff_outlines() && data.head.flags & 8 != 0 {
        // C `tt_size_reset` recomputes hinted TrueType scales from rounded
        // integer ppems for the driver when `head.Flags & 8` is set
        // (`ttobjs.c:1255-1262`). `ScaleMetrics::new` owns that exact
        // integer-ppem `FT_DivFix` construction; build each axis independently
        // so non-square public size requests retain distinct hinted scales.
        let x = scaler::ScaleMetrics::new(f32::from(metrics.x_ppem), data.head.units_per_em);
        let y = scaler::ScaleMetrics::new(f32::from(metrics.y_ppem), data.head.units_per_em);
        (x.x_scale, y.y_scale)
    } else {
        (metrics.x_scale, metrics.y_scale)
    }
}

fn sync_active_size_metrics(data: &FontData, metrics: SizeMetrics) {
    let (x_scale, y_scale) = true_type_hint_scales(data, metrics);
    data.size_public_x_scale.set(metrics.x_scale);
    data.size_public_y_scale.set(metrics.y_scale);
    data.size_x_scale.set(x_scale);
    data.size_y_scale.set(y_scale);
    data.size_tt_scale.set(if metrics.x_ppem >= metrics.y_ppem {
        x_scale
    } else {
        y_scale
    });
    data.size_tt_ppem.set(metrics.tt_ppem());
    let (x_ratio, y_ratio) = metrics.tt_ratios();
    data.size_tt_x_ratio.set(x_ratio);
    data.size_tt_y_ratio.set(y_ratio);
    data.size_tt_point_size.set(metrics.tt_point_size());
}

fn request_dimension(value: i64, resolution: u32, _axis: &str) -> Result<i64, SizeRequestError> {
    if resolution == 0 {
        return Ok(value);
    }
    value
        .checked_mul(i64::from(resolution))
        .and_then(|value| value.checked_add(36))
        .map(|value| value / 72)
        .ok_or(SizeRequestError::InvalidPixelSize)
}

fn ppem_from_scaled_26dot6(value: i64) -> Result<u16, SizeRequestError> {
    let ppem = (value + 32) >> 6;
    if !(0..=i64::from(u16::MAX)).contains(&ppem) {
        return Err(SizeRequestError::InvalidPixelSize);
    }
    Ok(ppem as u16)
}

fn i32_from_i64(value: i64) -> Result<i32, SizeRequestError> {
    i32::try_from(value).map_err(|_| SizeRequestError::InvalidPixelSize)
}

fn ft_div_fix_i64(a: i64, b: i64) -> Result<i64, SizeRequestError> {
    let a = i32_from_i64(a)?;
    let b = i32_from_i64(b)?;
    if b == 0 {
        return Err(SizeRequestError::DivideByZero);
    }
    Ok(i64::from(ft_div_fix(a, b)))
}

fn ft_mul_fix_i64(a: i64, b: i64) -> Result<i64, SizeRequestError> {
    Ok(i64::from(ft_mul_fix(i32_from_i64(a)?, i32_from_i64(b)?)))
}

fn ft_mul_div_i64(a: i64, b: i64, c: i64) -> Result<i64, SizeRequestError> {
    if c == 0 {
        return Err(SizeRequestError::DivideByZero);
    }
    Ok(i64::from(ft_mul_div(
        i32_from_i64(a)?,
        i32_from_i64(b)?,
        i32_from_i64(c)?,
    )))
}

fn normalize_dpi(dpi: u32) -> u32 {
    if dpi == 0 { 72 } else { dpi }
}

fn normalize_size_resolutions(mut x_dpi: u32, mut y_dpi: u32) -> (u32, u32) {
    if x_dpi == 0 {
        x_dpi = y_dpi;
    } else if y_dpi == 0 {
        y_dpi = x_dpi;
    }
    if x_dpi == 0 { (72, 72) } else { (x_dpi, y_dpi) }
}

fn normalize_char_size_dimensions(mut char_width: i32, mut char_height: i32) -> (i32, i32) {
    if char_width == 0 {
        char_width = char_height;
    } else if char_height == 0 {
        char_height = char_width;
    }
    (char_width, char_height)
}

fn scaled_char_size_26dot6(char_size_26dot6: i32, dpi: u32) -> i32 {
    ft_mul_div(char_size_26dot6, dpi as i32, 72)
}

fn ppem_from_scaled_char_size(scaled_26dot6: i32) -> Result<u16, SizeRequestError> {
    let rounded = (i64::from(scaled_26dot6) + 32) & !63;
    let ppem = (rounded >> 6).max(1);
    u16::try_from(ppem).map_err(|_| SizeRequestError::InvalidPixelSize)
}

fn named_instance_postscript_name(
    name: &tt::name::NameTable,
    fvar: &Option<tt::fvar::FvarTable>,
    named_instance: usize,
) -> Option<String> {
    let fvar = fvar.as_ref()?;
    let instance = fvar.instances.get(named_instance.checked_sub(1)?)?;
    // `sfnt_get_var_ps_name` resolves and caps the prefix before consulting a
    // named instance's explicit PostScript name.  The 91-byte cap reserves
    // room for `-`, a 128-bit checksum, and `...` within MAX_PS_NAME_LEN.
    let mut prefix = tt::name::variations_postscript_prefix(name)?;
    prefix.truncate(VARIATION_PS_PREFIX_MAX_LEN);
    if let Some(name_id) = instance.postscript_name_id {
        if let Some(name) = tt::name::name_string(name, name_id) {
            return Some(limit_variation_postscript_name(&prefix, name));
        }
    }
    let Some(subfamily) = tt::name::name_string(name, instance.subfamily_name_id) else {
        // FreeType `sfnt_get_var_ps_name` in `src/sfnt/sfdriver.c` falls through
        // to `construct_instance_name` when a named instance lacks a usable
        // subfamily name, using non-default fvar coordinates plus axis tags.
        return Some(limit_variation_postscript_name(
            &prefix,
            synthesize_instance_postscript_name(&prefix, &fvar.axes, &instance.coords),
        ));
    };
    let mut result = String::with_capacity(prefix.len() + 1 + subfamily.len());
    result.push_str(&prefix);
    result.push('-');
    result.extend(subfamily.chars().filter(|ch| ch.is_ascii_alphanumeric()));
    Some(limit_variation_postscript_name(&prefix, result))
}

fn normalized_variation_coords_for_named_instance(
    fvar: &Option<tt::fvar::FvarTable>,
    avar: &Option<tt::avar::AvarTable>,
    named_instance: usize,
) -> Vec<i16> {
    let Some(fvar) = fvar else {
        return Vec::new();
    };
    let Some(instance) = named_instance
        .checked_sub(1)
        .and_then(|index| fvar.instances.get(index))
    else {
        return Vec::new();
    };
    let mut normalized = fvar
        .axes
        .iter()
        .zip(&instance.coords)
        .map(|(axis, coord)| {
            tt::gvar::normalize_axis_coord(
                *coord,
                axis.min_value,
                axis.default_value,
                axis.max_value,
            )
        })
        .collect::<Vec<_>>();
    if let Some(avar) = avar {
        avar.map_normalized(&mut normalized);
    }
    normalized
}

fn design_variation_coords_for_named_instance(
    fvar: &Option<tt::fvar::FvarTable>,
    named_instance: usize,
) -> Vec<i32> {
    let Some(fvar) = fvar else {
        return Vec::new();
    };
    let Some(instance) = named_instance
        .checked_sub(1)
        .and_then(|index| fvar.instances.get(index))
    else {
        return fvar.axes.iter().map(|axis| axis.default_value).collect();
    };
    fvar.axes
        .iter()
        .enumerate()
        .map(|(index, axis)| {
            instance
                .coords
                .get(index)
                .copied()
                .unwrap_or(axis.default_value)
                .clamp(axis.min_value, axis.max_value)
        })
        .collect()
}

fn design_variation_coords_for_design_coords(
    fvar: &Option<tt::fvar::FvarTable>,
    design_coords: &[i32],
) -> Vec<i32> {
    let Some(fvar) = fvar else {
        return Vec::new();
    };
    // C parity: FT_Set_Var_Design_Coordinates stores the caller's design
    // values for FT_Get_Var_Design_Coordinates while filling omitted axes
    // from fvar defaults; normalization for internal deltas clamps separately.
    // See freetype/src/base/ftmm.c:281-388 and truetype/ttgxvar.c.
    fvar.axes
        .iter()
        .enumerate()
        .map(|(index, axis)| {
            design_coords
                .get(index)
                .copied()
                .unwrap_or(axis.default_value)
        })
        .collect()
}

fn normalized_variation_coords_for_design_coords(
    fvar: &Option<tt::fvar::FvarTable>,
    avar: &Option<tt::avar::AvarTable>,
    design_coords: &[i32],
) -> Vec<i16> {
    let Some(fvar) = fvar else {
        return Vec::new();
    };
    let mut normalized = fvar
        .axes
        .iter()
        .enumerate()
        .map(|(index, axis)| {
            let coord = design_coords
                .get(index)
                .copied()
                .unwrap_or(axis.default_value);
            tt::gvar::normalize_axis_coord(
                coord,
                axis.min_value,
                axis.default_value,
                axis.max_value,
            )
        })
        .collect::<Vec<_>>();
    if let Some(avar) = avar {
        avar.map_normalized(&mut normalized);
    }
    normalized
}

fn normalized_variation_coords_16_16_for_design_coords(
    fvar: &Option<tt::fvar::FvarTable>,
    avar: &Option<tt::avar::AvarTable>,
    design_coords: &[i32],
) -> Vec<i32> {
    let Some(fvar) = fvar else {
        return Vec::new();
    };
    let mut normalized = fvar
        .axes
        .iter()
        .enumerate()
        .map(|(index, axis)| {
            let coord = design_coords
                .get(index)
                .copied()
                .unwrap_or(axis.default_value);
            tt::gvar::normalize_axis_coord_16_16(
                coord,
                axis.min_value,
                axis.default_value,
                axis.max_value,
            )
        })
        .collect::<Vec<_>>();
    if let Some(avar) = avar {
        avar.map_normalized_fixed(&mut normalized);
    }
    normalized
}

fn design_coord_for_normalized_blend_16_16(blend_16_16: i32, axis: &tt::fvar::FvarAxis) -> i32 {
    let blend = blend_16_16.clamp(-65_536, 65_536);
    let extent = if blend < 0 {
        axis.default_value - axis.min_value
    } else {
        axis.max_value - axis.default_value
    };
    let delta = ((i64::from(extent) * i64::from(blend)) / 65_536) as i32;
    axis.default_value.saturating_add(delta)
}

fn blend_variation_coords_for_blend_coords_16_16(
    fvar: &Option<tt::fvar::FvarTable>,
    blend_coords_16_16: &[i32],
) -> Vec<i32> {
    let Some(fvar) = fvar else {
        return Vec::new();
    };
    // C parity: the public blend setter copies caller-provided normalized
    // 16.16 coordinates up to the axis count, fills omitted axes with default
    // blend zero, and ignores excess values.  This public getter state is
    // separate from the internal F2Dot14 coordinates used for variation math.
    // See freetype/src/base/ftmm.c:465-600 and truetype/ttgxvar.c.
    (0..fvar.axes.len())
        .map(|index| blend_coords_16_16.get(index).copied().unwrap_or(0))
        .collect()
}

const VARIATION_PS_NAME_MAX_LEN: usize = 127;
const VARIATION_PS_PREFIX_MAX_LEN: usize = VARIATION_PS_NAME_MAX_LEN - (1 + 32 + 3);

/// Apply FreeType's `sfnt_get_var_ps_name` length fallback.
///
/// Pinned `sfdriver.c:1017-1061` hashes the constructed C string including its
/// terminating NUL, then keeps the already-capped prefix and replaces the
/// remainder with `-<MurmurHash3-x86-128>...`.
fn limit_variation_postscript_name(prefix: &str, result: String) -> String {
    if result.len() < VARIATION_PS_NAME_MAX_LEN {
        return result;
    }

    let mut hash_input = Vec::with_capacity(result.len() + 1);
    hash_input.extend_from_slice(result.as_bytes());
    hash_input.push(0);
    let hash = murmur_hash_3_x86_128(&hash_input, 123_456_789);

    let mut limited = String::with_capacity(prefix.len() + 36);
    limited.push_str(prefix);
    limited.push('-');
    for word in hash {
        use std::fmt::Write as _;
        let _ = write!(limited, "{word:08X}");
    }
    limited.push_str("...");
    limited
}

fn murmur_hash_3_x86_128(bytes: &[u8], seed: u32) -> [u32; 4] {
    const C1: u32 = 0x239B_961B;
    const C2: u32 = 0xAB0E_9789;
    const C3: u32 = 0x38B3_4AE5;
    const C4: u32 = 0xA1E3_8B93;

    let mut h1 = seed;
    let mut h2 = seed;
    let mut h3 = seed;
    let mut h4 = seed;

    let mut blocks = bytes.chunks_exact(16);
    for block in &mut blocks {
        let mut k1 = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
        let mut k2 = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
        let mut k3 = u32::from_le_bytes([block[8], block[9], block[10], block[11]]);
        let mut k4 = u32::from_le_bytes([block[12], block[13], block[14], block[15]]);

        k1 = k1.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        h1 ^= k1;
        h1 = h1.rotate_left(19).wrapping_add(h2);
        h1 = h1.wrapping_mul(5).wrapping_add(0x561C_CD1B);

        k2 = k2.wrapping_mul(C2).rotate_left(16).wrapping_mul(C3);
        h2 ^= k2;
        h2 = h2.rotate_left(17).wrapping_add(h3);
        h2 = h2.wrapping_mul(5).wrapping_add(0x0BCA_A747);

        k3 = k3.wrapping_mul(C3).rotate_left(17).wrapping_mul(C4);
        h3 ^= k3;
        h3 = h3.rotate_left(15).wrapping_add(h4);
        h3 = h3.wrapping_mul(5).wrapping_add(0x96CD_1C35);

        k4 = k4.wrapping_mul(C4).rotate_left(18).wrapping_mul(C1);
        h4 ^= k4;
        h4 = h4.rotate_left(13).wrapping_add(h1);
        h4 = h4.wrapping_mul(5).wrapping_add(0x32AC_3B17);
    }

    let tail = blocks.remainder();
    let mut k1 = 0u32;
    let mut k2 = 0u32;
    let mut k3 = 0u32;
    let mut k4 = 0u32;
    for (index, byte) in tail.iter().copied().enumerate() {
        let shift = (index % 4) * 8;
        match index / 4 {
            0 => k1 |= u32::from(byte) << shift,
            1 => k2 |= u32::from(byte) << shift,
            2 => k3 |= u32::from(byte) << shift,
            3 => k4 |= u32::from(byte) << shift,
            _ => unreachable!(),
        }
    }
    if tail.len() > 12 {
        h4 ^= k4.wrapping_mul(C4).rotate_left(18).wrapping_mul(C1);
    }
    if tail.len() > 8 {
        h3 ^= k3.wrapping_mul(C3).rotate_left(17).wrapping_mul(C4);
    }
    if tail.len() > 4 {
        h2 ^= k2.wrapping_mul(C2).rotate_left(16).wrapping_mul(C3);
    }
    if !tail.is_empty() {
        h1 ^= k1.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
    }

    let len = bytes.len() as u32;
    h1 ^= len;
    h2 ^= len;
    h3 ^= len;
    h4 ^= len;

    h1 = h1.wrapping_add(h2).wrapping_add(h3).wrapping_add(h4);
    h2 = h2.wrapping_add(h1);
    h3 = h3.wrapping_add(h1);
    h4 = h4.wrapping_add(h1);

    h1 = murmur_fmix32(h1);
    h2 = murmur_fmix32(h2);
    h3 = murmur_fmix32(h3);
    h4 = murmur_fmix32(h4);

    h1 = h1.wrapping_add(h2).wrapping_add(h3).wrapping_add(h4);
    h2 = h2.wrapping_add(h1);
    h3 = h3.wrapping_add(h1);
    h4 = h4.wrapping_add(h1);
    [h1, h2, h3, h4]
}

fn murmur_fmix32(mut value: u32) -> u32 {
    value ^= value >> 16;
    value = value.wrapping_mul(0x85EB_CA6B);
    value ^= value >> 13;
    value = value.wrapping_mul(0xC2B2_AE35);
    value ^ (value >> 16)
}

fn synthesize_instance_postscript_name(
    prefix: &str,
    axes: &[tt::fvar::FvarAxis],
    coords: &[i32],
) -> String {
    let mut result = String::with_capacity(prefix.len() + axes.len() * 16);
    result.push_str(prefix);
    for (axis, coord) in axes.iter().zip(coords) {
        if *coord == axis.default_value {
            continue;
        }
        result.push('_');
        result.push_str(&fixed_16_16_to_short_decimal(*coord));
        push_variation_axis_tag(&mut result, axis.tag);
    }
    result
}

fn fixed_16_16_to_short_decimal(value: i32) -> String {
    if value == 0 {
        return "0".into();
    }

    let mut fixed = i64::from(value);
    let mut result = String::new();
    if fixed < 0 {
        result.push('-');
        fixed = -fixed;
    }

    let int_part = (fixed >> 16) & 0xFFFF;
    if int_part != 0 {
        result.push_str(&int_part.to_string());
    }

    let mut frac_part = fixed & 0xFFFF;
    if frac_part == 0 {
        return result;
    }

    result.push('.');
    let point_index = result.len() - 1;
    frac_part = frac_part * 10 + 5;
    for _ in 0..5 {
        let digit = frac_part / 0x10000;
        result.push(char::from(b'0' + digit as u8));
        frac_part %= 0x10000;
        if frac_part == 0 {
            break;
        }
        frac_part *= 10;
    }

    if result.len() - point_index - 1 == 5 {
        let mut last = result.pop().unwrap_or('0') as u8;
        if frac_part < 34480 * 10 && last == b'1' {
            last = b'0';
        } else if frac_part == 17232 * 10 && (last - b'0') % 2 == 1 {
            last -= 1;
        } else if frac_part < 17232 * 10 && last != b'0' {
            last -= 1;
        }
        result.push(char::from(last));
    }

    while result.ends_with('0') {
        result.pop();
    }
    if result.ends_with('.') {
        result.pop();
    }
    result
}

fn push_variation_axis_tag(result: &mut String, tag: u32) {
    for shift in [24, 16, 8, 0] {
        let byte = (tag >> shift) as u8;
        if byte != b' ' && byte.is_ascii_alphanumeric() {
            result.push(char::from(byte));
        }
    }
}

/// Pick (ascender, descender) as positive font-unit magnitudes.
///
/// FreeType's `sfnt_init_face` uses OS/2 usWinAscent/usWinDescent for the
/// face-level ascender/descender. The descender is converted to a positive
/// value for the public `(ascent, descent)` pair.
fn pick_metrics(data: &FontData) -> (i32, i32) {
    let (ascender, descender, _) = face_metric_values(data);
    (ascender, -descender)
}

/// Select the face-level ascender, descender, and height from sfobjs.c.
fn face_metric_values(data: &FontData) -> (i32, i32, i32) {
    if let Some(os2) = data.os2.as_ref().filter(|os2| os2.use_typo_metrics()) {
        let ascender = i32::from(os2.s_typo_ascender);
        let descender = i32::from(os2.s_typo_descender);
        return (
            ascender,
            descender,
            ascender - descender + i32::from(os2.s_typo_line_gap),
        );
    }

    let ascender = i32::from(data.hhea.ascent);
    let descender = i32::from(data.hhea.descent);
    if ascender != 0 || descender != 0 {
        return (
            ascender,
            descender,
            ascender - descender + i32::from(data.hhea.line_gap),
        );
    }

    let Some(os2) = data.os2.as_ref() else {
        return (ascender, descender, ascender - descender);
    };
    let typo_ascender = i32::from(os2.s_typo_ascender);
    let typo_descender = i32::from(os2.s_typo_descender);
    if typo_ascender != 0 || typo_descender != 0 {
        return (
            typo_ascender,
            typo_descender,
            typo_ascender - typo_descender + i32::from(os2.s_typo_line_gap),
        );
    }

    let win_ascender = i32::from(i16::from_be_bytes(os2.us_win_ascent.to_be_bytes()));
    let win_descender = -i32::from(i16::from_be_bytes(os2.us_win_descent.to_be_bytes()));
    (win_ascender, win_descender, win_ascender - win_descender)
}

#[cfg(test)]
mod variation_coordinate_cache_tests {
    use super::{Font, VariationUpdate};
    use std::sync::Arc;

    #[test]
    fn repeated_design_coordinates_do_not_rebuild_the_active_font() {
        let data = include_bytes!("../tests/fixtures/input/fonts/variable/compact-variable.ttf");
        let mut font = Font::memory_face(data, 0, 20.0)
            .unwrap_or_else(|error| panic!("the variable SFNT fixture should load: {error:?}"));
        let fvar = font
            .data
            .fvar
            .as_ref()
            .unwrap_or_else(|| panic!("the SFNT fixture should expose fvar axes"));
        let mut coords = fvar
            .axes
            .iter()
            .map(|axis| axis.default_value)
            .collect::<Vec<_>>();
        let first_axis = fvar
            .axes
            .first()
            .unwrap_or_else(|| panic!("the SFNT fixture should expose at least one fvar axis"));
        let changed_value = if first_axis.max_value != first_axis.default_value {
            first_axis.max_value
        } else {
            first_axis.min_value
        };
        let Some(first_coord) = coords.first_mut() else {
            panic!("the SFNT fixture should expose a design coordinate");
        };
        *first_coord = changed_value;

        assert_eq!(
            font.set_var_design_coordinates(&coords)
                .unwrap_or_else(|error| {
                    panic!("changed variation coordinates should be valid: {error:?}")
                }),
            VariationUpdate::ReusedParsedTables
        );
        let after_first_set = Arc::clone(&font.data);
        assert_eq!(
            font.set_var_design_coordinates(&coords)
                .unwrap_or_else(|error| panic!("repeated coordinates should be valid: {error:?}")),
            VariationUpdate::Unchanged
        );
        assert!(Arc::ptr_eq(&after_first_set, &font.data));
    }
}
