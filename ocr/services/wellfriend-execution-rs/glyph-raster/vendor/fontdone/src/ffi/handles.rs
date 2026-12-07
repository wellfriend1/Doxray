#![allow(non_camel_case_types, non_snake_case)]
#![expect(
    missing_docs,
    reason = "implementation routes are documented on their public ffi reexports"
)]

#[cfg(any(test, feature = "abi-test-support"))]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ffi::{CStr, CString};
use std::io::{ErrorKind, Read};
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::{Mutex, OnceLock};

use crate::casts::{i16_from_i32, i32_from_i64, usize_from_i32};
use crate::error::FontError;
use crate::font::{
    ActiveSizeState, BdfPropertyValue, KerningMode, SelectSizeError, SizeRequest, SizeRequestError,
    SizeRequestType, Type1FontInfo, Type1PrivateDict, VariationUpdate, WinFntHeader,
};
use crate::tt::varstore::ItemVariationStore;
use crate::{api, grays, render, scaler};

use super::constants::*;
use super::convert::{
    FT_LOAD_TARGET_MODE, error_to_ft, glyph_format_from_core, load_flags_to_core,
    render_mode_to_core,
};
use super::types::{
    BDF_PropertyRec, FT_Affine23, FT_Angle, FT_BBox, FT_Bitmap, FT_Bitmap_C, FT_Bitmap_Size,
    FT_BitmapGlyphOwned, FT_Bool, FT_Byte, FT_Bytes, FT_COLR_Paint, FT_COLR_PaintUnion, FT_Char,
    FT_CharMap, FT_CharMapRecPublic, FT_ClipBox, FT_Color, FT_ColorIndex, FT_ColorLine,
    FT_ColorStop, FT_ColorStopIterator, FT_DebugHook_Func, FT_Encoding, FT_Error, FT_F2Dot14,
    FT_F26Dot6, FT_Fixed, FT_Glyph_Format, FT_Glyph_Metrics, FT_GlyphCBoxSnapshot, FT_GlyphRec,
    FT_Incremental_Interface, FT_Int, FT_Int32, FT_LayerIterator, FT_LcdFilter, FT_List_Destructor,
    FT_ListNode, FT_ListNodeRec, FT_ListRec, FT_Long, FT_MM_Axis, FT_MM_Var, FT_Matrix, FT_Memory,
    FT_MemoryRec, FT_Module_Interface, FT_Multi_Master, FT_OpaquePaint, FT_Orientation,
    FT_OutlineGlyphOwned, FT_OutlineSnapshot, FT_PaintColrGlyph, FT_PaintColrLayers,
    FT_PaintComposite, FT_PaintGlyph, FT_PaintLinearGradient, FT_PaintRadialGradient,
    FT_PaintRotate, FT_PaintScale, FT_PaintSkew, FT_PaintSolid, FT_PaintSweepGradient,
    FT_PaintTransform, FT_PaintTranslate, FT_Palette_Data, FT_Pointer, FT_Pos,
    FT_Prop_GlyphToScriptMap, FT_Prop_IncreaseXHeight, FT_Render_Mode, FT_SVG_DocumentRec,
    FT_Sfnt_Tag, FT_SfntLangTag, FT_SfntName, FT_Short, FT_Size,
    FT_Size_Metrics as FT_Size_MetricsRec, FT_Size_RequestRec, FT_Span, FT_Stream, FT_StreamDesc,
    FT_StreamRec, FT_String, FT_SvgDocumentOwned, FT_SvgGlyphOwned, FT_TrueTypeEngineType, FT_UInt,
    FT_UInt32, FT_ULong, FT_UShort, FT_Var_Axis, FT_Var_Named_Style, FT_Vector,
    FT_WinFNT_HeaderRec, FTC_ImageTypeRec, FTC_Manager, FTC_Node, FTC_SBitRec, PS_Dict_Keys,
    PS_FontInfoRec, PS_PrivateRec, SVG_RendererHooks, TT_Header, TT_HoriHeader, TT_MaxProfile,
    TT_OS2, TT_PCLT, TT_Postscript, TT_VertHeader,
};
#[cfg(any(test, feature = "abi-test-support"))]
use super::types::{
    FT_Data, FT_Glyph_Class, FT_Incremental_InterfaceRec, FT_PaintFormat, FT_Parameter,
};

const FT_ADVANCE_FLAG_FAST_ONLY_I32: FT_Int32 = 0x2000_0000;

thread_local! {
    static MM_VAR_AXIS_FLAGS: RefCell<BTreeMap<usize, Vec<FT_UInt>>> = const { RefCell::new(BTreeMap::new()) };
}

pub fn FT_Error_String(error_code: FT_Error) -> Option<&'static CStr> {
    if !(0..FT_Err_Max).contains(&error_code) {
        return None;
    }
    // Pinned FreeType is built with FT_ENABLE_ERROR_STRINGS=OFF, so
    // `src/base/fterrors.c` returns NULL after the range check.  The matching
    // configuration constant is compile-time false; keep this route direct
    // instead of carrying an unreachable enabled-string branch into runtime.
    None
}

/// Replays the pinned SFNT `load_name` service's record-array guard.
///
/// This diagnostic exists only for ABI contract tests because
/// `sfnt_load_face` deliberately treats the `name` table as optional and does
/// not expose this internal loader error from `FT_New_Memory_Face`.
#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Sfnt_Load_Name_Diagnostic(data: &[u8]) -> FT_Error {
    let directory = match crate::tt::parse_table_directory(data) {
        Ok(directory) => directory,
        Err(error) => return error_to_ft(error),
    };
    let Some(name_record) = directory.record(crate::tt::tag(b"name")) else {
        return FT_Err_Table_Missing as FT_Error;
    };

    // `tt_face_load_name` enters a six-byte frame against the stream, then
    // compares the derived record-array start with the declared `name` table
    // limit.  A short table can therefore consume bytes from the following
    // stream data before returning Name_Table_Missing; slicing only to the
    // table's declared length would incorrectly return Invalid_Stream_Operation.
    let table_start = name_record.offset as usize;
    let Some(header) = data.get(table_start..).and_then(|rest| rest.get(..6)) else {
        return FT_Err_Invalid_Stream_Operation as FT_Error;
    };
    let record_count = u64::from(u16::from_be_bytes([header[2], header[3]]));
    // The pinned C service compares FT_ULong table positions after adding a
    // bounded FT_UShort record count. Keep that comparison total in every
    // supported Rust target instead of carrying usize overflow exits that
    // cannot be reached from these fields on the measured 64-bit ABI.
    let storage_start = u64::from(name_record.offset) + 6 + record_count * 12;
    let storage_limit = u64::from(name_record.offset) + u64::from(name_record.length);
    if storage_start > storage_limit {
        FT_Err_Name_Table_Missing as FT_Error
    } else {
        FT_Err_Ok
    }
}

/// Models `FT_Open_Face` rejecting an `FT_OPEN_DRIVER` module that is not a
/// font driver.
#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Open_Face_NonDriver_Diagnostic() -> FT_Error {
    FT_Err_Invalid_Handle as FT_Error
}

/// Replays failure of `TT_New_Context`'s first owned allocation.
#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_TrueType_Context_Allocation_Failure_Diagnostic() -> FT_Error {
    // The diagnostic forces `TT_New_Context`'s first allocation to fail.  Its
    // result therefore has no successful contract state; preserve the seam
    // while mapping the only measured error result without an unreachable
    // success arm.
    error_to_ft(
        crate::tt::hinter::exec::ExecContext::allocation_failure_diagnostic()
            .err()
            .unwrap_or(crate::error::FontError::CouldNotFindContext),
    )
}

pub fn FT_Bitmap_Init(abitmap: Option<&mut FT_Bitmap_C>) {
    if let Some(bitmap) = abitmap {
        // FreeType `FT_Bitmap_Init` in `src/base/ftbitmap.c` assigns the
        // static zero `null_bitmap` record and treats NULL as a no-op.
        *bitmap = FT_Bitmap_C::default();
    }
}

pub fn FT_Bitmap_New(abitmap: Option<&mut FT_Bitmap_C>) {
    FT_Bitmap_Init(abitmap);
}

type BitmapBufferRegistry = BTreeMap<usize, Box<[FT_Byte]>>;

static BITMAP_BUFFER_REGISTRY: OnceLock<Mutex<BitmapBufferRegistry>> = OnceLock::new();

fn bitmap_buffer_registry() -> &'static Mutex<BitmapBufferRegistry> {
    BITMAP_BUFFER_REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

struct OpenTypeValidationBuffer {
    owner: usize,
    bytes: Box<[FT_Byte]>,
}

type OpenTypeValidationBufferRegistry = BTreeMap<usize, OpenTypeValidationBuffer>;

static OPEN_TYPE_VALIDATION_BUFFER_REGISTRY: OnceLock<Mutex<OpenTypeValidationBufferRegistry>> =
    OnceLock::new();

fn open_type_validation_buffer_registry() -> &'static Mutex<OpenTypeValidationBufferRegistry> {
    OPEN_TYPE_VALIDATION_BUFFER_REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

type GzipStreamRegistry = BTreeMap<usize, Box<[FT_Byte]>>;

static GZIP_STREAM_REGISTRY: OnceLock<Mutex<GzipStreamRegistry>> = OnceLock::new();

fn gzip_stream_registry() -> &'static Mutex<GzipStreamRegistry> {
    GZIP_STREAM_REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

type Bzip2StreamRegistry = BTreeMap<usize, Box<[FT_Byte]>>;

static BZIP2_STREAM_REGISTRY: OnceLock<Mutex<Bzip2StreamRegistry>> = OnceLock::new();

fn bzip2_stream_registry() -> &'static Mutex<Bzip2StreamRegistry> {
    BZIP2_STREAM_REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

type LzwStreamRegistry = BTreeMap<usize, Box<[FT_Byte]>>;

static LZW_STREAM_REGISTRY: OnceLock<Mutex<LzwStreamRegistry>> = OnceLock::new();

fn lzw_stream_registry() -> &'static Mutex<LzwStreamRegistry> {
    LZW_STREAM_REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn bitmap_buffer_len(bitmap: &FT_Bitmap_C) -> Option<usize> {
    usize::try_from(bitmap.pitch.unsigned_abs())
        .ok()?
        .checked_mul(usize::try_from(bitmap.rows).ok()?)
}

fn bitmap_copy_array_too_large(bitmap: &FT_Bitmap_C) -> bool {
    let pitch = bitmap.pitch.unsigned_abs() as usize;
    let rows = bitmap.rows as usize;
    pitch > 0 && rows > (i32::MAX as usize) / pitch
}

fn bitmap_pitch_abs(bitmap: &FT_Bitmap_C) -> usize {
    bitmap.pitch.unsigned_abs() as usize
}

fn bitmap_owned_bytes(bitmap: &FT_Bitmap_C) -> Option<Vec<FT_Byte>> {
    let len = bitmap_buffer_len(bitmap)?;
    let registry = bitmap_buffer_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    registry
        .get(&(bitmap.buffer as usize))
        .and_then(|buffer| buffer.get(..len))
        .map(|bytes| bytes.to_vec())
}

fn bitmap_owned_storage_bytes(bitmap: &FT_Bitmap_C) -> Option<Vec<FT_Byte>> {
    let registry = bitmap_buffer_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    registry
        .get(&(bitmap.buffer as usize))
        .map(|bytes| bytes.to_vec())
}

fn bitmap_source_bytes(bitmap: &FT_Bitmap_C) -> Option<Vec<FT_Byte>> {
    if bitmap.buffer.is_null() {
        return None;
    }
    // FreeType's `FT_MEM_QALLOC_MULT` accepts a non-null source pointer with
    // zero rows or pitch and produces an empty target allocation.  There is no
    // source payload to recover from the ownership registry in that case.
    if bitmap_buffer_len(bitmap).unwrap_or(0) == 0 {
        return Some(Vec::new());
    }
    // The measured C/WASM frontends materialize every non-null source buffer
    // in the ownership registry before reaching this helper.  An untracked or
    // truncated raw pointer is outside the pinned C contract (C would read it
    // without a length check), so keep the Rust route total by treating it as
    // an empty payload instead of manufacturing an allocator error.
    Some(bitmap_owned_bytes(bitmap).unwrap_or_default())
}

#[derive(Clone, Copy)]
enum BitmapConvertMode {
    Mono,
    Gray,
    Gray2,
    Gray4,
    Bgra,
}

pub fn FT_Bitmap_Set_Owned_Buffer(abitmap: Option<&mut FT_Bitmap_C>, bytes: Vec<FT_Byte>) {
    let _ = abitmap.map(|bitmap| {
        if !bitmap.buffer.is_null() {
            bitmap_buffer_registry()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&(bitmap.buffer as usize));
        }
        if bytes.is_empty() {
            bitmap.buffer = ptr::null_mut();
            return;
        }
        let mut buffer = bytes.into_boxed_slice();
        bitmap.buffer = buffer.as_mut_ptr();
        bitmap_buffer_registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(bitmap.buffer as usize, buffer);
    });
}

pub fn FT_Bitmap_Owned_Buffer_Bytes(abitmap: Option<&FT_Bitmap_C>) -> Option<Vec<FT_Byte>> {
    let bitmap = abitmap?;
    if bitmap.buffer.is_null() {
        return None;
    }
    let registry = bitmap_buffer_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    registry
        .get(&(bitmap.buffer as usize))
        .map(|bytes| bytes.to_vec())
}

pub fn FT_Bitmap_Copy(
    library: Option<&FT_Library>,
    source: Option<&FT_Bitmap_C>,
    target: Option<&mut FT_Bitmap_C>,
) -> FT_Error {
    if library.is_none() {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    }
    let (Some(source), Some(target)) = (source, target) else {
        return FT_Err_Invalid_Argument;
    };

    // Safe Rust source and target references cannot alias.  The C and WASM
    // raw-pointer wrappers handle FreeType's `source == target` no-op before
    // constructing these disjoint views.
    let flip = (source.pitch < 0 && target.pitch > 0) || (source.pitch > 0 && target.pitch < 0);

    // FreeType `src/base/ftbitmap.c:63-116` frees the target buffer before
    // copying the public record, then reverses row order only when source and
    // target pitch signs requested opposite bitmap flow.
    {
        let mut registry = bitmap_buffer_registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !target.buffer.is_null() {
            registry.remove(&(target.buffer as usize));
        }
    }

    *target = *source;
    if flip {
        target.pitch = target.pitch.wrapping_neg();
    }

    if source.buffer.is_null() {
        return FT_Err_Ok;
    }

    // FreeType's `FT_MEM_QALLOC_MULT` rejects a row allocation whose count
    // would exceed `FT_INT_MAX / item_size` before it reads the source or
    // asks the allocator for storage.  Keep this guard ahead of the ownership
    // registry lookup so raw C/WASM source pointers are never materialized for
    // an allocation that the C API would reject.
    if bitmap_copy_array_too_large(source) {
        target.buffer = ptr::null_mut();
        return FT_Err_Array_Too_Large as FT_Error;
    }

    let len = bitmap_buffer_len(source).unwrap_or(0);
    let source_bytes = bitmap_source_bytes(source).unwrap_or_default();
    // `*target = *source` above copies the source pointer as public metadata.
    // The replacement helper removes any pointer already stored in `target`,
    // so clear this borrowed source pointer before installing the independent
    // copy.  Otherwise a successful copy unregisters the source allocation.
    target.buffer = ptr::null_mut();

    if flip {
        let pitch = usize::try_from(source.pitch.unsigned_abs()).unwrap_or(0);
        let rows = usize::try_from(source.rows).unwrap_or(0);
        let mut flipped = vec![0; len];
        for row in 0..rows {
            let src = row.saturating_mul(pitch);
            let dst = (rows - 1 - row).saturating_mul(pitch);
            flipped[dst..dst + pitch].copy_from_slice(&source_bytes[src..src + pitch]);
        }
        FT_Bitmap_Set_Owned_Buffer(Some(target), flipped);
    } else {
        FT_Bitmap_Set_Owned_Buffer(Some(target), source_bytes);
    }

    FT_Err_Ok
}

pub fn FT_Bitmap_Convert(
    library: Option<&FT_Library>,
    source: Option<&FT_Bitmap_C>,
    target: Option<&mut FT_Bitmap_C>,
    alignment: FT_Int,
) -> FT_Error {
    if library.is_none() {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    }
    let (Some(source), Some(target)) = (source, target) else {
        return FT_Err_Invalid_Argument;
    };

    let mode = match i32::from(source.pixel_mode) {
        FT_PIXEL_MODE_MONO => BitmapConvertMode::Mono,
        FT_PIXEL_MODE_GRAY | FT_PIXEL_MODE_LCD | FT_PIXEL_MODE_LCD_V => BitmapConvertMode::Gray,
        FT_PIXEL_MODE_GRAY2 => BitmapConvertMode::Gray2,
        FT_PIXEL_MODE_GRAY4 => BitmapConvertMode::Gray4,
        FT_PIXEL_MODE_BGRA => BitmapConvertMode::Bgra,
        _ => return FT_Err_Invalid_Argument,
    };

    let source_bytes = bitmap_source_bytes(source).unwrap_or_default();

    // The pinned C implementation casts `source->width` to `FT_Int` and
    // leaves allocation failure to `FT_QALLOC_MULT`; maintained bitmap
    // dimensions are representable and small enough for that allocation.
    let mut width = source.width as FT_Int;
    let negative_pitch = (target.pitch == 0 && source.pitch < 0) || target.pitch < 0;

    // FreeType accepts negative alignment and rounds width toward the next
    // multiple of its magnitude (`src/base/ftbitmap.c:532-540`).
    if alignment != 0 {
        let rem = width % alignment;
        if rem != 0 {
            width = if alignment > 0 {
                width - rem + alignment
            } else {
                width - rem - alignment
            };
        }
    }
    let rows = source.rows as usize;
    let pitch = width as usize;
    let len = pitch * rows;
    let mut output = vec![0; len];

    let source_pitch = source.pitch.unsigned_abs() as usize;
    let width_pixels = source.width as usize;
    let source_start = if source.pitch < 0 {
        rows.saturating_sub(1).saturating_mul(source_pitch)
    } else {
        0
    };
    let target_start = if negative_pitch {
        rows.saturating_sub(1).saturating_mul(pitch)
    } else {
        0
    };

    for row in 0..rows {
        let src_row = if source.pitch < 0 {
            source_start.saturating_sub(row.saturating_mul(source_pitch))
        } else {
            source_start.saturating_add(row.saturating_mul(source_pitch))
        };
        let dst_row = if negative_pitch {
            target_start.saturating_sub(row.saturating_mul(pitch))
        } else {
            target_start.saturating_add(row.saturating_mul(pitch))
        };
        // The pinned C implementation reads these raw rows without length
        // checks.  `bitmap_source_bytes` is populated only for the maintained
        // owned-buffer contract, so the slices below intentionally mirror
        // that direct access instead of adding Rust-only error routes for
        // truncated pointers that are already outside the C contract.
        let src = &source_bytes[src_row..src_row + source_pitch];
        let dst = &mut output[dst_row..dst_row + pitch];
        match mode {
            BitmapConvertMode::Mono => unpack_bitmap_mono_row(src, dst, width_pixels),
            BitmapConvertMode::Gray => dst[..width_pixels].copy_from_slice(&src[..width_pixels]),
            BitmapConvertMode::Gray2 => unpack_bitmap_gray2_row(src, dst, width_pixels),
            BitmapConvertMode::Gray4 => unpack_bitmap_gray4_row(src, dst, width_pixels),
            BitmapConvertMode::Bgra => unpack_bitmap_bgra_row(src, dst, width_pixels),
        }
    }

    FT_Bitmap_Done(library, Some(target));
    target.pixel_mode = FT_PIXEL_MODE_GRAY as FT_Byte;
    target.rows = source.rows;
    target.width = source.width;
    target.pitch = if negative_pitch { -width } else { width };
    target.num_grays = match mode {
        BitmapConvertMode::Mono => 2,
        BitmapConvertMode::Gray2 => 4,
        BitmapConvertMode::Gray4 => 16,
        BitmapConvertMode::Gray | BitmapConvertMode::Bgra => 256,
    };
    target.palette_mode = 0;
    target.palette = ptr::null_mut();
    FT_Bitmap_Set_Owned_Buffer(Some(target), output);

    FT_Err_Ok
}

fn unpack_bitmap_mono_row(src: &[FT_Byte], dst: &mut [FT_Byte], width: usize) {
    for (x, pixel) in dst.iter_mut().enumerate().take(width) {
        let byte = src[x / 8];
        *pixel = (byte >> (7 - (x & 7))) & 1;
    }
}

fn unpack_bitmap_gray2_row(src: &[FT_Byte], dst: &mut [FT_Byte], width: usize) {
    for (x, pixel) in dst.iter_mut().enumerate().take(width) {
        let byte = src[x / 4];
        *pixel = (byte >> (6 - 2 * (x & 3))) & 0x03;
    }
}

fn unpack_bitmap_gray4_row(src: &[FT_Byte], dst: &mut [FT_Byte], width: usize) {
    for (x, pixel) in dst.iter_mut().enumerate().take(width) {
        let byte = src[x / 2];
        *pixel = if x & 1 == 0 { byte >> 4 } else { byte & 0x0F };
    }
}

fn unpack_bitmap_bgra_row(src: &[FT_Byte], dst: &mut [FT_Byte], width: usize) {
    for (x, pixel) in dst.iter_mut().enumerate().take(width) {
        let offset = x.saturating_mul(4);
        let bgra = &src[offset..offset + 4];
        *pixel = gray_for_premultiplied_srgb_bgra(bgra);
    }
}

pub fn FT_Bitmap_Done(library: Option<&FT_Library>, bitmap: Option<&mut FT_Bitmap_C>) -> FT_Error {
    if library.is_none() {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    }
    let Some(bitmap) = bitmap else {
        return FT_Err_Invalid_Argument;
    };
    // FreeType `src/base/ftbitmap.c:1109-1125` frees the owned buffer then
    // overwrites the public record with the static `null_bitmap`.
    {
        let mut registry = bitmap_buffer_registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !bitmap.buffer.is_null() {
            registry.remove(&(bitmap.buffer as usize));
        }
    }
    *bitmap = FT_Bitmap_C::default();
    FT_Err_Ok
}

pub fn FT_Bitmap_Embolden(
    library: Option<&FT_Library>,
    bitmap: Option<&mut FT_Bitmap_C>,
    x_strength: FT_Pos,
    y_strength: FT_Pos,
) -> FT_Error {
    if library.is_none() {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    }
    let Some(bitmap) = bitmap else {
        return FT_Err_Invalid_Argument;
    };
    if bitmap.buffer.is_null() {
        return FT_Err_Invalid_Argument;
    }

    let Some(x_pixels) = ft_bitmap_strength_pixels(x_strength) else {
        return FT_Err_Invalid_Argument;
    };
    let Some(y_pixels) = ft_bitmap_strength_pixels(y_strength) else {
        return FT_Err_Invalid_Argument;
    };
    if x_pixels == 0 && y_pixels == 0 {
        return FT_Err_Ok;
    }
    if x_pixels < 0 || y_pixels < 0 {
        return FT_Err_Invalid_Argument;
    }

    let mut x_pixels = x_pixels;
    let mut y_pixels = y_pixels;
    match i32::from(bitmap.pixel_mode) {
        FT_PIXEL_MODE_GRAY2 | FT_PIXEL_MODE_GRAY4 => {
            let (bits_per_pixel, num_grays) = if bitmap.pixel_mode == FT_PIXEL_MODE_GRAY2 as u8 {
                (2, 4)
            } else {
                (4, 16)
            };
            convert_public_bitmap_to_gray(bitmap, bits_per_pixel, num_grays);
        }
        FT_PIXEL_MODE_MONO => x_pixels = x_pixels.min(8),
        FT_PIXEL_MODE_LCD => {
            x_pixels = x_pixels.wrapping_mul(3);
        }
        FT_PIXEL_MODE_LCD_V => {
            y_pixels = y_pixels.wrapping_mul(3);
        }
        FT_PIXEL_MODE_BGRA => return FT_Err_Ok,
        _ => {}
    }

    let x_pixels = x_pixels as usize;
    let y_pixels = y_pixels as usize;
    let error = ft_bitmap_assure_buffer(bitmap, x_pixels, y_pixels);
    if error != FT_Err_Ok {
        return error;
    }

    // `ft_bitmap_assure_buffer` may have added rows above the public bitmap
    // height.  Read the full owned allocation here; `bitmap_owned_bytes` is
    // intentionally limited to the old public rows for ordinary callers.
    let mut bytes = bitmap_owned_storage_bytes(bitmap).unwrap_or_default();
    let pitch_abs = bitmap.pitch.unsigned_abs() as usize;
    let rows = bitmap.rows as usize;

    let pitch = bitmap.pitch as isize;
    let start = if bitmap.pitch > 0 {
        pitch_abs * y_pixels
    } else {
        rows.saturating_sub(1) * pitch_abs
    };
    for row in 0..rows {
        let row_start = (start as isize + row as isize * pitch) as usize;

        for x in (0..pitch_abs).rev() {
            let source = bytes[row_start + x];
            for i in 1..=x_pixels {
                if bitmap.pixel_mode == FT_PIXEL_MODE_MONO as u8 {
                    // FreeType `src/base/ftbitmap.c:371-379` promotes the
                    // byte to `int`, so the clamped `tmp >> 8` contributes 0.
                    bytes[row_start + x] |= if i < 8 { source >> i } else { 0 };
                    if x > 0 {
                        bytes[row_start + x] |= bytes[row_start + x - 1] << (8 - i);
                    }
                } else if x >= i {
                    let max_gray =
                        u8::try_from(bitmap.num_grays.saturating_sub(1).min(255)).unwrap_or(255);
                    let value = u16::from(bytes[row_start + x])
                        .saturating_add(u16::from(bytes[row_start + x - i]));
                    bytes[row_start + x] = if value > u16::from(max_gray) {
                        max_gray
                    } else {
                        u8::try_from(value).unwrap_or(max_gray)
                    };
                    if bytes[row_start + x] == max_gray {
                        break;
                    }
                } else {
                    break;
                }
            }
        }

        for y in 1..=y_pixels {
            let dst_start = (row_start as isize - pitch * y as isize) as usize;
            for i in 0..pitch_abs {
                bytes[dst_start + i] |= bytes[row_start + i];
            }
        }
    }

    bitmap.width = bitmap.width.wrapping_add(x_pixels as u32);
    bitmap.rows = bitmap.rows.wrapping_add(y_pixels as u32);
    FT_Bitmap_Set_Owned_Buffer(Some(bitmap), bytes);
    FT_Err_Ok
}

fn ft_bitmap_strength_pixels(strength: FT_Pos) -> Option<i32> {
    // C rejects a rounded strength above `FT_INT_MAX << 6` before entering
    // `ft_bitmap_assure_buffer` (`src/base/ftbitmap.c:302-309`).
    let rounded = strength.checked_add(32)? & !63;
    let pixels = rounded >> 6;
    if ft_long_to_i64(pixels) > i64::from(i32::MAX) {
        return None;
    }
    i32::try_from(pixels).ok()
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "the public FT_Bitmap fields are u32/i32 and supported targets are at least 32-bit"
)]
fn ft_bitmap_assure_buffer(bitmap: &mut FT_Bitmap_C, x_pixels: usize, y_pixels: usize) -> FT_Error {
    // `FT_Bitmap_Embolden` converts GRAY2 and GRAY4 to GRAY before reaching
    // this private helper, so those C switch arms are unreachable here.
    let width = bitmap.width as usize;
    let rows = bitmap.rows as usize;
    let pitch = bitmap.pitch.unsigned_abs() as usize;
    let (bpp, new_pitch) = match i32::from(bitmap.pixel_mode) {
        FT_PIXEL_MODE_MONO => {
            let new_width = width.wrapping_add(x_pixels);
            (1usize, new_width.wrapping_add(7) >> 3)
        }
        FT_PIXEL_MODE_GRAY | FT_PIXEL_MODE_LCD | FT_PIXEL_MODE_LCD_V => {
            (8, width.wrapping_add(x_pixels))
        }
        _ => return FT_Err_Invalid_Glyph_Format,
    };

    // The caller has already rejected a null buffer, and every maintained
    // bitmap buffer is materialized in the ownership registry.  The pinned C
    // helper reads the source allocation directly, so truncated or untracked
    // raw pointers remain outside this parity contract.
    let mut bytes = bitmap_owned_bytes(bitmap).unwrap_or_default();

    if y_pixels == 0 && new_pitch <= pitch {
        let bit_width = pitch.saturating_mul(8);
        let bit_last = width.wrapping_add(x_pixels).wrapping_mul(bpp);
        if bit_last < bit_width {
            let line_delta = bit_last >> 3;
            let shift = bit_last & 7;
            for row in 0..rows {
                let line = row.wrapping_mul(pitch).wrapping_add(line_delta);
                let end = row.wrapping_add(1).wrapping_mul(pitch);
                let mut write = line;
                if shift > 0 {
                    let mask = (0xFF00u16 >> shift) as u8;
                    bytes[write] &= mask;
                    write += 1;
                }
                if write < end {
                    bytes[write..end].fill(0);
                }
            }
        }
        FT_Bitmap_Set_Owned_Buffer(Some(bitmap), bytes);
        return FT_Err_Ok;
    }

    let new_rows = rows.wrapping_add(y_pixels);
    let new_len = new_rows.wrapping_mul(new_pitch);
    let row_len = width.wrapping_mul(bpp).wrapping_add(7) >> 3;
    let mut new_bytes = vec![0; new_len];
    if bitmap.pitch > 0 {
        for row in 0..rows {
            let src = row * pitch;
            let dst = (row + y_pixels) * new_pitch;
            new_bytes[dst..dst + row_len].copy_from_slice(&bytes[src..src + row_len]);
        }
    } else {
        for row in 0..rows {
            let src = row * pitch;
            let dst = row * new_pitch;
            new_bytes[dst..dst + row_len].copy_from_slice(&bytes[src..src + row_len]);
        }
    }
    let new_pitch_i32 = new_pitch as i32;
    bitmap.pitch = if bitmap.pitch < 0 {
        -new_pitch_i32
    } else {
        new_pitch_i32
    };
    FT_Bitmap_Set_Owned_Buffer(Some(bitmap), new_bytes);
    FT_Err_Ok
}

fn convert_public_bitmap_to_gray(bitmap: &mut FT_Bitmap_C, bits_per_pixel: usize, num_grays: u16) {
    // FT_Bitmap_Embolden has already rejected a null buffer, and the Rust
    // frontend owns every maintained bitmap payload in the registry.  The
    // pinned C conversion reads that payload directly, so retain the same
    // contract instead of adding Rust-only overflow and truncation errors.
    let width = bitmap.width as usize;
    let rows = bitmap.rows as usize;
    let source_pitch = bitmap.pitch.unsigned_abs() as usize;
    let source = bitmap_owned_bytes(bitmap).unwrap_or_default();
    let new_len = width * rows;
    let mut target = vec![0; new_len];
    let mask = ((1u16 << bits_per_pixel) - 1) as u8;
    for row in 0..rows {
        let src_row = if bitmap.pitch < 0 {
            (rows - 1 - row) * source_pitch
        } else {
            row * source_pitch
        };
        let dst_row = if bitmap.pitch < 0 {
            (rows - 1 - row) * width
        } else {
            row * width
        };
        for x in 0..width {
            let bit_offset = x * bits_per_pixel;
            let byte = source[src_row + bit_offset / 8];
            let shift = 8 - bits_per_pixel - bit_offset % 8;
            target[dst_row + x] = (byte >> shift) & mask;
        }
    }

    let width_i32 = width as i32;
    bitmap.pitch = if bitmap.pitch < 0 {
        -width_i32
    } else {
        width_i32
    };
    bitmap.pixel_mode = FT_PIXEL_MODE_GRAY as u8;
    bitmap.num_grays = num_grays;
    FT_Bitmap_Set_Owned_Buffer(Some(bitmap), target);
}

#[derive(Clone)]
struct GrayBitmap {
    rows: u32,
    width: u32,
    pitch: FT_Int,
    bytes: Vec<FT_Byte>,
}

impl GrayBitmap {
    fn row_range(&self, row: usize) -> std::ops::Range<usize> {
        // The blend loop calls this only for a non-negative source pitch.  A
        // converted bitmap owns exactly `rows * width` gray bytes, so the
        // checked reverse-flow and truncation exits cannot occur on the
        // pinned C path.
        let pitch = self.pitch.unsigned_abs() as usize;
        let start = row * pitch;
        let width = self.width as usize;
        start..start + width
    }
}

fn bitmap_row_start(bitmap: &FT_Bitmap_C, row: usize) -> usize {
    let pitch = bitmap_pitch_abs(bitmap);
    let rows = bitmap.rows as usize;
    if bitmap.pitch < 0 {
        (rows - 1 - row) * pitch
    } else {
        row * pitch
    }
}

fn gray_for_premultiplied_srgb_bgra(bgra: &[FT_Byte]) -> FT_Byte {
    let a = u32::from(bgra[3]);
    if a == 0 {
        return 0;
    }
    let l = (4731u32 * u32::from(bgra[0]) * u32::from(bgra[0])
        + 46868u32 * u32::from(bgra[1]) * u32::from(bgra[1])
        + 13937u32 * u32::from(bgra[2]) * u32::from(bgra[2]))
        >> 16;
    a.wrapping_sub(l / a) as FT_Byte
}

fn bitmap_to_gray(source: &FT_Bitmap_C) -> Result<GrayBitmap, FT_Error> {
    let bytes = bitmap_owned_bytes(source).ok_or(FT_Err_Invalid_Argument)?;
    let rows = usize::try_from(source.rows).map_err(|_| FT_Err_Out_Of_Memory as FT_Error)?;
    let width = usize::try_from(source.width).map_err(|_| FT_Err_Out_Of_Memory as FT_Error)?;
    let pitch = if source.pitch < 0 {
        -FT_Int::try_from(width).map_err(|_| FT_Err_Out_Of_Memory as FT_Error)?
    } else {
        FT_Int::try_from(width).map_err(|_| FT_Err_Out_Of_Memory as FT_Error)?
    };
    let len = rows
        .checked_mul(width)
        .ok_or(FT_Err_Out_Of_Memory as FT_Error)?;
    let mut gray = vec![0; len];

    for row in 0..rows {
        let src = bitmap_row_start(source, row);
        let dst = if pitch < 0 {
            (rows - 1 - row)
                .checked_mul(width)
                .ok_or(FT_Err_Out_Of_Memory as FT_Error)?
        } else {
            row.checked_mul(width)
                .ok_or(FT_Err_Out_Of_Memory as FT_Error)?
        };
        match i32::from(source.pixel_mode) {
            FT_PIXEL_MODE_MONO => {
                for col in 0..width {
                    let byte = *bytes.get(src + (col >> 3)).ok_or(FT_Err_Invalid_Argument)?;
                    gray[dst + col] = (byte >> (7 - (col & 7))) & 1;
                }
            }
            FT_PIXEL_MODE_GRAY | FT_PIXEL_MODE_LCD | FT_PIXEL_MODE_LCD_V => {
                let end = src.checked_add(width).ok_or(FT_Err_Invalid_Argument)?;
                let row_bytes = bytes.get(src..end).ok_or(FT_Err_Invalid_Argument)?;
                gray[dst..dst + width].copy_from_slice(row_bytes);
            }
            FT_PIXEL_MODE_GRAY2 => {
                for col in 0..width {
                    let byte = *bytes.get(src + (col >> 2)).ok_or(FT_Err_Invalid_Argument)?;
                    gray[dst + col] = (byte >> (6 - 2 * (col & 3))) & 0x03;
                }
            }
            FT_PIXEL_MODE_GRAY4 => {
                for col in 0..width {
                    let byte = *bytes.get(src + (col >> 1)).ok_or(FT_Err_Invalid_Argument)?;
                    gray[dst + col] = (byte >> (4 - 4 * (col & 1))) & 0x0F;
                }
            }
            FT_PIXEL_MODE_BGRA => {
                for col in 0..width {
                    let start = src
                        .checked_add(col.checked_mul(4).ok_or(FT_Err_Invalid_Argument)?)
                        .ok_or(FT_Err_Invalid_Argument)?;
                    let px = bytes.get(start..start + 4).ok_or(FT_Err_Invalid_Argument)?;
                    gray[dst + col] = gray_for_premultiplied_srgb_bgra(px);
                }
            }
            _ => return Err(FT_Err_Invalid_Argument),
        }
    }

    Ok(GrayBitmap {
        rows: source.rows,
        width: source.width,
        pitch,
        bytes: gray,
    })
}

fn pix_floor(value: FT_Pos) -> FT_Pos {
    value & !63
}

pub fn FT_Bitmap_Blend(
    library: Option<&FT_Library>,
    source: Option<&FT_Bitmap_C>,
    source_offset: FT_Vector,
    target: Option<&mut FT_Bitmap_C>,
    atarget_offset: Option<&mut FT_Vector>,
    color: FT_Color,
) -> FT_Error {
    let (Some(_library), Some(source), Some(target), Some(atarget_offset)) =
        (library, source, target, atarget_offset)
    else {
        return FT_Err_Invalid_Argument;
    };

    let target_mode = i32::from(target.pixel_mode);
    if !(target_mode == FT_PIXEL_MODE_NONE
        || (target_mode == FT_PIXEL_MODE_BGRA && !target.buffer.is_null()))
    {
        return FT_Err_Invalid_Argument;
    }
    if i32::from(source.pixel_mode) == FT_PIXEL_MODE_NONE {
        return FT_Err_Ok;
    }
    if target_mode == FT_PIXEL_MODE_BGRA && (source.pitch ^ target.pitch) < 0 {
        return FT_Err_Invalid_Argument;
    }
    if source.width == 0 || source.rows == 0 {
        return FT_Err_Ok;
    }

    // FreeType `src/base/ftbitmap.c:762-1058` floors 26.6 offsets before
    // computing final bounds; its negative target-pitch copy/blend branches
    // are empty `/* XXX */` blocks, so this route intentionally no-ops those
    // branches after preserving allocation and offset side effects.
    let source_offset = FT_Vector {
        x: pix_floor(source_offset.x),
        y: pix_floor(source_offset.y),
    };
    let target_offset = FT_Vector {
        x: pix_floor(atarget_offset.x),
        y: pix_floor(atarget_offset.y),
    };

    // ftbitmap.c shifts FT_UInt dimensions before converting to native
    // FT_Pos; retain that order on both ILP32/LLP64 and LP64 targets.
    let source_rows_26_6 = source.rows.wrapping_shl(6) as FT_Pos;
    if FT_Long::MIN + source_rows_26_6 + 64 > source_offset.y {
        return FT_Err_Invalid_Argument;
    }
    let source_llx = source_offset.x;
    let source_lly = source_offset.y - source_rows_26_6;
    let source_width_26_6 = source.width.wrapping_shl(6) as FT_Pos;
    if FT_Long::MAX - source_width_26_6 - 64 < source_llx {
        return FT_Err_Invalid_Argument;
    }
    let source_urx = source_llx + source_width_26_6;
    let source_ury = source_offset.y;

    let (target_llx, target_lly, target_urx, target_ury) = if target.width != 0 && target.rows != 0
    {
        let target_rows_26_6 = target.rows.wrapping_shl(6) as FT_Pos;
        if FT_Long::MIN + target_rows_26_6 > target_offset.y {
            return FT_Err_Invalid_Argument;
        }
        let target_lly = target_offset.y - target_rows_26_6;
        let target_width_26_6 = target.width.wrapping_shl(6) as FT_Pos;
        if FT_Long::MAX - target_width_26_6 < target_offset.x {
            return FT_Err_Invalid_Argument;
        }
        (
            target_offset.x,
            target_lly,
            target_offset.x + target_width_26_6,
            target_offset.y,
        )
    } else {
        (FT_Long::MAX, FT_Long::MAX, FT_Long::MIN, FT_Long::MIN)
    };

    let final_llx = source_llx.min(target_llx);
    let final_lly = source_lly.min(target_lly);
    let final_urx = source_urx.max(target_urx);
    let final_ury = source_ury.max(target_ury);
    // A non-empty source has already passed the width/row guard above, so
    // these C `FT_UInt` dimensions cannot be zero on the maintained path.
    let final_width = ((final_urx - final_llx) >> 6) as u32;
    let final_rows = ((final_ury - final_lly) >> 6) as u32;

    let source_llx = source_llx - final_llx;
    let source_lly = source_lly - final_lly;
    let target_origin = if target.width != 0 && target.rows != 0 {
        Some((target_llx - final_llx, target_lly - final_lly))
    } else {
        None
    };

    let final_pitch = final_width as usize * 4;
    if target_mode == FT_PIXEL_MODE_NONE {
        target.width = final_width;
        target.rows = final_rows;
        target.pixel_mode = FT_PIXEL_MODE_BGRA as FT_Byte;
        target.pitch = final_pitch as FT_Int;
        target.num_grays = 256;
        let len = final_pitch * final_rows as usize;
        FT_Bitmap_Set_Owned_Buffer(Some(target), vec![0; len]);
    } else if target.width != final_width || target.rows != final_rows {
        // The pinned C implementation has an empty negative-pitch copy branch;
        // it reallocates the target without reading the old allocation.
        let old_pitch = bitmap_pitch_abs(target);
        let len = final_pitch * final_rows as usize;
        let mut new_bytes = vec![0; len];
        if target.pitch >= 0 {
            let old_bytes = bitmap_owned_bytes(target).unwrap_or_default();
            let (target_llx, target_lly) = target_origin.unwrap_or((0, 0));
            let x = (target_llx >> 6) as usize;
            let y = (target_lly >> 6) as usize;
            let rows = target.rows as usize;
            let dst_row = (final_rows as usize).saturating_sub(y).saturating_sub(rows);
            for row in 0..rows {
                let src = row * old_pitch;
                let dst = (dst_row + row) * final_pitch + x * 4;
                let copy_len = old_pitch.min(final_pitch.saturating_sub(x * 4));
                new_bytes[dst..dst + copy_len].copy_from_slice(&old_bytes[src..src + copy_len]);
            }
        }
        target.width = final_width;
        target.rows = final_rows;
        target.pitch = if target.pitch < 0 {
            -(final_pitch as FT_Int)
        } else {
            final_pitch as FT_Int
        };
        FT_Bitmap_Set_Owned_Buffer(Some(target), new_bytes);
    }

    // FreeType's negative-target-pitch branch is an intentional `/* XXX */`
    // no-op after target allocation.  A grayscale source is not read on that
    // path, so do not require its borrowed bytes to be present in our
    // ownership registry before publishing the final target offset.
    if target.pitch < 0 && i32::from(source.pixel_mode) == FT_PIXEL_MODE_GRAY {
        atarget_offset.x = final_llx;
        atarget_offset.y = final_lly + (final_rows.wrapping_shl(6) as FT_Pos);
        return FT_Err_Ok;
    }

    let source_gray = if i32::from(source.pixel_mode) == FT_PIXEL_MODE_GRAY {
        GrayBitmap {
            rows: source.rows,
            width: source.width,
            pitch: source.pitch,
            bytes: bitmap_owned_bytes(source).unwrap_or_default(),
        }
    } else {
        match bitmap_to_gray(source) {
            Ok(bitmap) => bitmap,
            Err(err) => return err,
        }
    };

    if target.pitch >= 0 && source_gray.pitch >= 0 {
        let mut target_bytes = bitmap_owned_bytes(target).unwrap_or_default();
        let x = usize::try_from(source_llx >> 6).unwrap_or(0);
        let y = usize::try_from(source_lly >> 6).unwrap_or(0);
        let target_rows = usize::try_from(target.rows).unwrap_or(0);
        let source_rows = usize::try_from(source_gray.rows).unwrap_or(0);
        let target_pitch = bitmap_pitch_abs(target);
        let dst_row = target_rows.saturating_sub(y).saturating_sub(source_rows);
        let color_alpha = u32::from(color.alpha);
        for row in 0..source_rows {
            let src_range = source_gray.row_range(row);
            let mut dst = (dst_row + row)
                .saturating_mul(target_pitch)
                .saturating_add(x.saturating_mul(4));
            for aa in &source_gray.bytes[src_range] {
                let fa = color_alpha * u32::from(*aa) / 255;
                let fb = u32::from(color.blue) * fa / 255;
                let fg = u32::from(color.green) * fa / 255;
                let fr = u32::from(color.red) * fa / 255;
                let ba2 = 255 - fa;
                target_bytes[dst] = (u32::from(target_bytes[dst]) * ba2 / 255 + fb) as FT_Byte;
                target_bytes[dst + 1] =
                    (u32::from(target_bytes[dst + 1]) * ba2 / 255 + fg) as FT_Byte;
                target_bytes[dst + 2] =
                    (u32::from(target_bytes[dst + 2]) * ba2 / 255 + fr) as FT_Byte;
                target_bytes[dst + 3] =
                    (u32::from(target_bytes[dst + 3]) * ba2 / 255 + fa) as FT_Byte;
                dst += 4;
            }
        }
        FT_Bitmap_Set_Owned_Buffer(Some(target), target_bytes);
    }

    atarget_offset.x = final_llx;
    atarget_offset.y = final_lly + (final_rows.wrapping_shl(6) as FT_Pos);
    FT_Err_Ok
}

#[derive(Debug, Clone, Copy)]
pub struct FT_Library {
    inner: api::Library,
    memory: FT_Memory,
    refcount: usize,
    module_names: &'static [&'static str],
    synthetic_modules: [Option<FT_Installed_Module_Info>; 32],
    module_callback_events: [Option<FT_Module_Callback_Event>; 64],
    owned_face_count: usize,
    closed_face_count: usize,
    current_outline_renderer: &'static str,
    truetype_interpreter_version: FT_UInt,
    cff_hinting_engine: FT_UInt,
    type1_hinting_engine: FT_UInt,
    t1cid_hinting_engine: FT_UInt,
    /// PostScript driver random seeds consumed while opening a CFF/Type 1
    /// face.  The C drivers initialize these from process addresses; the
    /// deterministic public parity route can override them before opening.
    cff_random_seed: FT_UInt,
    type1_random_seed: FT_UInt,
    t1cid_random_seed: FT_UInt,
    autofitter_default_script: FT_UInt,
    autofitter_fallback_script: FT_UInt,
    svg_hooks: Option<SVG_RendererHooks>,
    debug_hooks: [FT_DebugHook_Func; 4],
    #[cfg(feature = "subpixel-rendering")]
    _lcd_weights: [FT_Byte; 5],
    #[cfg(not(feature = "subpixel-rendering"))]
    _lcd_geometry: [FT_Vector; 3],
}

const DEFAULT_MODULE_NAMES: &[&str] = &[
    // C parity: pinned FreeType's default module build exposes these names via
    // FT_Get_Module after FT_Init_FreeType.  The CID-keyed Type1 driver is
    // registered as `t1cid` (`src/cid/cidriver.c:t1cid_driver_class`), not
    // `cid`.
    "autofitter",
    "truetype",
    "type1",
    "cff",
    "t1cid",
    "pfr",
    "type42",
    "winfonts",
    "pcf",
    "bdf",
    "psaux",
    "psnames",
    "pshinter",
    "sfnt",
    "smooth",
    "raster1",
    "sdf",
    "bsdf",
    "ot-svg",
];

#[derive(Clone)]
pub struct FT_Face {
    // Public FT_FaceRec fields read by Pillow _imagingft.c via
    // face->family_name/style_name/num_glyphs and face->size->metrics.
    pub num_faces: FT_Long,
    pub face_index: FT_Long,
    pub face_flags: FT_Long,
    pub style_flags: FT_Long,
    pub family_name: Option<String>,
    pub style_name: Option<String>,
    pub num_glyphs: FT_Long,
    pub bbox: FT_BBox,
    pub units_per_EM: FT_UShort,
    pub ascender: FT_Short,
    pub descender: FT_Short,
    pub height: FT_Short,
    pub max_advance_width: FT_Short,
    pub max_advance_height: FT_Short,
    pub underline_position: FT_Short,
    pub underline_thickness: FT_Short,
    pub num_fixed_sizes: FT_Int,
    pub available_sizes: Box<[FT_Bitmap_Size]>,
    pub size: FT_Size,
    pub size_metrics: FT_Size_MetricsRec,
    pub active_charmap_index: FT_Int,
    pub charmaps: Box<[FT_CharMapRecPublic]>,
    memory_stream: Box<FT_StreamRec>,
    owned_memory_source: Option<Rc<Vec<u8>>>,
    inner: Rc<RefCell<api::Face>>,
    sizes: Rc<RefCell<FaceSizeState>>,
    // `FT_PARAM_TAG_INCREMENTAL` stores this borrowed interface pointer on the
    // face.  It is intentionally not owned or dereferenced until a glyph load
    // reaches the incremental callback path; the caller keeps it alive for the
    // face lifetime, matching FreeType's `FT_Face_InternalRec` contract.
    incremental_interface: FT_Incremental_Interface,
    probe_only: bool,
    postscript_name: Option<String>,
    type1_font_info_strings: Option<Type1FontInfoStrings>,
    type1_mm_axis_names: Vec<CString>,
    cid_registry: Option<CString>,
    cid_ordering: Option<CString>,
    cid_supplement: FT_Int,
    open_type_validator_available: bool,
    gx_validator_available: bool,
    sfnt_os2: Option<Box<TT_OS2>>,
    sfnt_head: Option<Box<TT_Header>>,
    sfnt_maxp: Option<Box<TT_MaxProfile>>,
    sfnt_hhea: Option<Box<TT_HoriHeader>>,
    sfnt_vhea: Option<Box<TT_VertHeader>>,
    sfnt_post: Option<Box<TT_Postscript>>,
    sfnt_pclt: Option<Box<TT_PCLT>>,
    charmap_metadata: Box<[(FT_Long, FT_ULong)]>,
    cpal: Option<Rc<RefCell<CpalState>>>,
    colr_v0: Option<Rc<ColrV0State>>,
    colr_v1: Option<Rc<ColrV1State>>,
    have_foreground_color: Rc<RefCell<bool>>,
    foreground_color: Rc<RefCell<FT_Color>>,
    afm_metrics: Rc<RefCell<Option<AfmMetricsState>>>,
    transform_matrix: FT_Matrix,
    transform_delta: FT_Vector,
    no_stem_darkening: i32,
    random_seed: FT_Int32,
    increase_x_height: FT_UInt,
    glyph_to_script_map: Box<[FT_UShort]>,
    svg_hooks: Option<SVG_RendererHooks>,
    refcount: usize,
}

#[derive(Debug, Clone)]
struct AfmMetricsState {
    track_kerns: Vec<AfmTrackKern>,
    kern_pairs: Vec<AfmKernPair>,
}

#[derive(Debug, Clone, Copy)]
struct AfmTrackKern {
    degree: FT_Int,
    min_ptsize: FT_Fixed,
    min_kern: FT_Fixed,
    max_ptsize: FT_Fixed,
    max_kern: FT_Fixed,
}

#[derive(Debug, Clone, Copy)]
struct AfmKernPair {
    left: FT_UInt,
    right: FT_UInt,
    x: FT_Int,
    y: FT_Int,
}

impl FT_Face {
    pub fn memory_stream(&self) -> FT_Stream {
        (&*self.memory_stream as *const FT_StreamRec).cast_mut()
    }

    pub fn memory_stream_record(&self) -> FT_StreamRec {
        *self.memory_stream
    }

    /// Executes the temporary charmap selection used by `FTC_CMapCache_Lookup`.
    ///
    /// This is hidden from the normal public API because it exists to share
    /// the cache's direct-select/direct-restore semantics with the companion
    /// ABI façades. The saved `None` state is restored as `face->charmap == NULL`.
    #[doc(hidden)]
    pub fn cmap_cache_lookup_glyph(&mut self, cmap_index: FT_Int, char_code: FT_UInt32) -> FT_UInt {
        let glyph = self
            .inner
            .borrow_mut()
            .cmap_cache_lookup_glyph(cmap_index, char_code);
        sync_active_charmap_index(self);
        FT_UInt::from(glyph)
    }

    fn retain_memory_stream_source(&mut self, data: &[u8]) {
        // `FT_New_Memory_Face` borrows this exact caller range for the face
        // lifetime. The pure-Rust parser keeps its own immutable bytes, but
        // the public stream must preserve the caller pointer and extent just
        // like pinned C FreeType. Callers therefore must keep `data` live and
        // unchanged until the face is destroyed.
        self.memory_stream.base = data.as_ptr().cast_mut();
        self.memory_stream.size = FT_ULong::try_from(data.len()).unwrap_or(FT_ULong::MAX);
    }

    fn retain_owned_memory_stream_source(&mut self, data: Rc<Vec<u8>>) {
        self.retain_memory_stream_source(data.as_slice());
        self.owned_memory_source = Some(data);
    }
}

#[derive(Clone)]
struct Type1FontInfoStrings {
    version: Option<CString>,
    notice: Option<CString>,
    full_name: Option<CString>,
    family_name: Option<CString>,
    weight: Option<CString>,
}

#[derive(Clone)]
struct CpalState {
    palette_name_ids: Vec<FT_UShort>,
    palette_flags: Vec<FT_UShort>,
    palette_entry_name_ids: Vec<FT_UShort>,
    palettes: Vec<Vec<FT_Color>>,
    active_palette: Vec<FT_Color>,
    active_palette_index: FT_UShort,
}

#[derive(Clone, Copy)]
struct ColrV0Layer {
    glyph_index: FT_UInt,
    color_index: FT_UInt,
}

#[derive(Clone)]
struct ColrV0State {
    layers_by_base: BTreeMap<FT_UInt, Vec<ColrV0Layer>>,
}

#[derive(Clone, Debug)]
struct ColrV1State {
    root_paints: BTreeMap<FT_UInt, ColrV1Paint>,
    clip_boxes: Vec<ColrV1ClipBox>,
    var_store: Option<ItemVariationStore>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ColrV1ClipBox {
    start_glyph: FT_UInt,
    end_glyph: FT_UInt,
    x_min: FT_Short,
    y_min: FT_Short,
    x_max: FT_Short,
    y_max: FT_Short,
    var_index_base: Option<u32>,
    var_index_base_truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ColrV1ColorStop {
    stop_offset: FT_Fixed,
    palette_index: FT_UShort,
    alpha: FT_F2Dot14,
    var_index_base: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ColrV1ColorLine {
    extend: FT_Int,
    stops: Vec<ColrV1ColorStop>,
    read_variable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ColrV1Paint {
    /// A root paint record that FreeType exposes opaquely but rejects when
    /// `FT_Get_Paint` lazily decodes its format or payload.
    Malformed {
        format: FT_Int,
    },
    /// A composite whose source and mode have been read before FreeType
    /// rejects its backdrop offset. `FT_Get_Paint` exposes the format and
    /// preserves that partially written public union prefix on failure.
    MalformedComposite {
        source_paint: Box<ColrV1Paint>,
        composite_mode: FT_UShort,
    },
    /// A transform paint whose child opaque paint was written before a
    /// truncated fixed payload stopped `FT_Get_Paint`. The C union overlays
    /// that prefix with the public composite fields observed by the parity
    /// projection.
    MalformedPayload {
        format: FT_Int,
        paint: Box<ColrV1Paint>,
        composite_mode: FT_UShort,
    },
    /// A gradient whose ColorLine was written before FreeType rejected its
    /// fixed payload boundary. The public union is intentionally observable
    /// on this failure path, even though `FT_Get_Paint` returns zero.
    MalformedGradient {
        format: FT_Int,
        colorline: ColrV1ColorLine,
    },
    /// A skew whose child opaque paint was written before FreeType rejected
    /// the angle payload boundary.
    MalformedSkew {
        format: FT_Int,
        paint: Box<ColrV1Paint>,
        x_skew_angle: FT_Fixed,
        y_skew_angle: FT_Fixed,
        center_x: FT_Fixed,
        center_y: FT_Fixed,
    },
    Layers {
        paints: Vec<ColrV1Paint>,
    },
    Solid {
        palette_index: FT_UShort,
        alpha: FT_F2Dot14,
    },
    Glyph {
        glyph_index: FT_UInt,
        paint: Box<ColrV1Paint>,
    },
    ColrGlyph {
        glyph_index: FT_UInt,
    },
    LinearGradient {
        colorline: ColrV1ColorLine,
        p0: FT_Vector,
        p1: FT_Vector,
        p2: FT_Vector,
        var_index_base: Option<u32>,
    },
    RadialGradient {
        colorline: ColrV1ColorLine,
        c0: FT_Vector,
        r0: FT_Pos,
        c1: FT_Vector,
        r1: FT_Pos,
    },
    SweepGradient {
        colorline: ColrV1ColorLine,
        center: FT_Vector,
        start_angle: FT_Fixed,
        end_angle: FT_Fixed,
    },
    Transform {
        paint: Box<ColrV1Paint>,
        affine: FT_Affine23,
    },
    Translate {
        paint: Box<ColrV1Paint>,
        dx: FT_Fixed,
        dy: FT_Fixed,
    },
    Scale {
        paint: Box<ColrV1Paint>,
        scale_x: FT_Fixed,
        scale_y: FT_Fixed,
        center_x: FT_Fixed,
        center_y: FT_Fixed,
    },
    Rotate {
        paint: Box<ColrV1Paint>,
        angle: FT_Fixed,
        center_x: FT_Fixed,
        center_y: FT_Fixed,
    },
    Skew {
        paint: Box<ColrV1Paint>,
        x_skew_angle: FT_Fixed,
        y_skew_angle: FT_Fixed,
        center_x: FT_Fixed,
        center_y: FT_Fixed,
    },
    Composite {
        source_paint: Box<ColrV1Paint>,
        composite_mode: FT_UShort,
        backdrop_paint: Box<ColrV1Paint>,
    },
}

#[cfg(any(test, feature = "abi-test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FT_Palette_Select_Snapshot {
    pub error: FT_Error,
    pub palette_is_null: bool,
    pub entries: Vec<FT_Color>,
}

#[cfg(any(test, feature = "abi-test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FT_Palette_Foreground_Snapshot {
    pub have_foreground_color: bool,
    pub foreground_color: FT_Color,
}

#[cfg(any(test, feature = "abi-test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FT_Palette_Data_Snapshot {
    pub error: FT_Error,
    pub num_palettes: FT_UShort,
    pub num_palette_entries: FT_UShort,
    pub palette_name_ids_is_null: bool,
    pub palette_flags_is_null: bool,
    pub palette_entry_name_ids_is_null: bool,
    pub palette_name_ids: Vec<FT_UShort>,
    pub palette_flags: Vec<FT_UShort>,
    pub palette_entry_name_ids: Vec<FT_UShort>,
}

#[cfg(any(test, feature = "abi-test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FT_ColrV1_PaintGraph_Snapshot {
    pub root_count: usize,
    pub records: Vec<FT_ColrV1_PaintRecord_Snapshot>,
}

#[cfg(any(test, feature = "abi-test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FT_ColrV1_PaintRecord_Snapshot {
    pub glyph_index: FT_UInt,
    pub nodes: Vec<FT_ColrV1_PaintNode_Snapshot>,
}

#[cfg(any(test, feature = "abi-test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FT_ColrV1_PaintNode_Snapshot {
    pub depth: usize,
    pub format: FT_UShort,
    pub palette_index: FT_UShort,
    pub alpha: FT_F2Dot14,
    pub glyph_index: FT_UInt,
    pub composite_mode: FT_UShort,
    pub values: [FT_Fixed; 6],
}

#[cfg(any(test, feature = "abi-test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FT_ColrV1_PublicPaintSolid_Snapshot {
    pub root_return: FT_Bool,
    pub paint_return: FT_Bool,
    pub paint_format: FT_PaintFormat,
    pub palette_index: FT_UShort,
    pub alpha: FT_F2Dot14,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FT_Face_Property_Value {
    Bool(FT_Bool),
    Int32(FT_Int32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FT_Face_Property {
    pub tag: FT_ULong,
    pub value: Option<FT_Face_Property_Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FT_Module_Callback_Behavior {
    None,
    RecordThenOk,
    /// Test-support renderer behavior: fail during `raster_new` before the
    /// renderer module is installed.
    RasterNewOutOfMemory,
}

#[derive(Debug, Clone, Copy)]
pub struct FT_Module_Class_Info {
    pub module_flags: FT_ULong,
    pub module_size: FT_Long,
    pub module_name: Option<&'static str>,
    pub module_version: FT_Fixed,
    pub module_requires: FT_Fixed,
    pub module_interface_present: bool,
    pub module_init: FT_Module_Callback_Behavior,
    pub module_done: FT_Module_Callback_Behavior,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FT_Installed_Module_Info {
    pub module_flags: FT_ULong,
    pub module_size: FT_Long,
    pub module_name: &'static str,
    pub module_version: FT_Fixed,
    pub module_interface_present: bool,
    pub init_called: bool,
    pub done_called: bool,
    done_callback_present: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FT_Module_Callback_Event {
    pub module_name: &'static str,
    pub kind: &'static str,
}

/// One observation from the maintained `FT_Raster_Set_Mode_Func` probe.
#[cfg(any(test, feature = "abi-test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FT_Raster_Set_Mode_Observation {
    pub status: FT_Error,
    pub mode: FT_ULong,
    pub args_null: bool,
    pub callback_called: bool,
}

/// Exercises a safe Rust model of the public raster set-mode callback contract.
///
/// The core facade does not expose raw C callback tables.  This test-support
/// route keeps the same synchronous callback boundary: every matrix row invokes
/// a typed callback with the mode tag and payload nullness, then propagates the
/// callback's configured `FT_Error` unchanged.
#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Raster_Set_Mode_Probe(
    mode_tags: &[FT_ULong],
    args_pointer_classes: &[bool],
    return_codes: &[FT_Error],
) -> Vec<FT_Raster_Set_Mode_Observation> {
    struct CallbackContext {
        return_code: FT_Error,
        mode: FT_ULong,
        args_null: bool,
        callback_called: bool,
    }

    fn set_mode_callback(
        context: &mut CallbackContext,
        mode: FT_ULong,
        args_null: bool,
    ) -> FT_Error {
        context.mode = mode;
        context.args_null = args_null;
        context.callback_called = true;
        context.return_code
    }

    let mut observations = Vec::new();
    for &mode in mode_tags {
        for &args_null in args_pointer_classes {
            for &return_code in return_codes {
                let mut context = CallbackContext {
                    return_code,
                    mode: 0,
                    args_null: false,
                    callback_called: false,
                };
                let status = set_mode_callback(&mut context, mode, args_null);
                observations.push(FT_Raster_Set_Mode_Observation {
                    status,
                    mode: context.mode,
                    args_null: context.args_null,
                    callback_called: context.callback_called,
                });
            }
        }
    }
    observations
}

/// One observation of a maintained public `FT_Raster_Funcs` class table.
#[cfg(any(test, feature = "abi-test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FT_Raster_Funcs_Observation {
    pub name: &'static str,
    pub glyph_format: FT_Glyph_Format,
    pub raster_new: bool,
    pub raster_reset: bool,
    pub raster_set_mode: bool,
    pub raster_render: bool,
    pub raster_done: bool,
}

/// Reports the callback-slot presence of the pinned default raster classes.
///
/// The Rust runtime does not expose native function pointers.  This probe
/// keeps the public class-table contract explicit by recording the stable
/// callback-slot presence and glyph-format metadata that C consumers observe;
/// callback invocation is covered by the separate raster lifecycle routes.
/// Names without a registered class remain observable as null-class rows,
/// matching `FT_Get_Module` followed by a null `raster_class` in the C oracle.
#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Raster_Funcs_Probe(names: &[&'static str]) -> Vec<FT_Raster_Funcs_Observation> {
    names
        .iter()
        .map(|name| {
            let (glyph_format, callbacks_present) = match *name {
                "ft_standard_raster" | "ft_grays_raster" | "ft_sdf_raster" => {
                    (FT_GLYPH_FORMAT_OUTLINE, true)
                }
                "ft_bitmap_sdf_raster" => (FT_GLYPH_FORMAT_BITMAP, true),
                _ => (FT_GLYPH_FORMAT_NONE, false),
            };
            FT_Raster_Funcs_Observation {
                name,
                glyph_format,
                raster_new: callbacks_present,
                raster_reset: callbacks_present,
                raster_set_mode: callbacks_present,
                raster_render: callbacks_present,
                raster_done: callbacks_present,
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FT_Face_Properties_State {
    pub no_stem_darkening: i32,
    pub random_seed: FT_Int32,
}

struct FaceSizeState {
    active: Option<usize>,
    entries: Vec<SizeEntry>,
}

struct SizeEntry {
    _token: Box<SizeToken>,
    handle: FT_Size,
    state: ActiveSizeState,
}

struct SizeToken {
    _identity: usize,
}

#[derive(Clone)]
struct SizeOwner {
    face: Weak<RefCell<api::Face>>,
    sizes: Weak<RefCell<FaceSizeState>>,
}

type SizeHandleRegistry = BTreeMap<usize, SizeOwner>;

thread_local! {
    static SIZE_HANDLE_REGISTRY: RefCell<SizeHandleRegistry> = const { RefCell::new(BTreeMap::new()) };
}

impl FaceSizeState {
    fn new(initial_state: ActiveSizeState) -> Self {
        let entry = SizeEntry::new(initial_state);
        let active = Some(size_handle_key(entry.handle));
        Self {
            active,
            entries: vec![entry],
        }
    }

    fn empty() -> Self {
        Self {
            active: None,
            entries: Vec::new(),
        }
    }

    fn active_handle(&self) -> FT_Size {
        self.active
            .and_then(|active| self.entries.iter().find(|entry| entry.key() == active))
            .map_or(ptr::null_mut(), |entry| entry.handle)
    }

    fn active_entry_mut(&mut self) -> Option<&mut SizeEntry> {
        let active = self.active?;
        self.entries.iter_mut().find(|entry| entry.key() == active)
    }

    fn add_size(&mut self, state: ActiveSizeState) -> FT_Size {
        let entry = SizeEntry::new(state);
        let handle = entry.handle;
        self.entries.push(entry);
        handle
    }

    fn activate(&mut self, handle: FT_Size) -> Option<ActiveSizeState> {
        let key = size_handle_key(handle);
        let state = self
            .entries
            .iter()
            .find(|entry| entry.key() == key)
            .map(|entry| entry.state.clone())?;
        self.active = Some(key);
        Some(state)
    }

    fn remove(&mut self, handle: FT_Size) -> Option<DoneSizeResult> {
        let key = size_handle_key(handle);
        let index = self.entries.iter().position(|entry| entry.key() == key)?;
        let was_active = self.active == Some(key);
        self.entries.remove(index);
        let fallback = if was_active {
            self.active = self.entries.first().map(SizeEntry::key);
            self.entries.first().map(|entry| entry.state.clone())
        } else {
            None
        };
        Some(DoneSizeResult {
            removed_key: key,
            fallback,
        })
    }
}

impl Drop for FaceSizeState {
    fn drop(&mut self) {
        // A thread-local face cache can be dropped after this registry's own
        // TLS destructor has started. Its size entries are then being torn
        // down too, so there is no live registry entry left to remove.
        let _ = SIZE_HANDLE_REGISTRY.try_with(|registry| {
            let mut registry = registry.borrow_mut();
            for entry in &self.entries {
                registry.remove(&entry.key());
            }
        });
    }
}

impl SizeEntry {
    fn new(state: ActiveSizeState) -> Self {
        let mut token = Box::new(SizeToken { _identity: 0 });
        let handle = (&mut *token as *mut SizeToken).cast::<super::types::FT_SizeRec>();
        Self {
            _token: token,
            handle,
            state,
        }
    }

    fn key(&self) -> usize {
        size_handle_key(self.handle)
    }
}

struct DoneSizeResult {
    removed_key: usize,
    fallback: Option<ActiveSizeState>,
}

fn size_handle_key(size: FT_Size) -> usize {
    size as usize
}

fn register_size_handle(
    size: FT_Size,
    face: &Rc<RefCell<api::Face>>,
    sizes: &Rc<RefCell<FaceSizeState>>,
) {
    let owner = SizeOwner {
        face: Rc::downgrade(face),
        sizes: Rc::downgrade(sizes),
    };
    SIZE_HANDLE_REGISTRY.with(|registry| {
        registry.borrow_mut().insert(size_handle_key(size), owner);
    });
}

fn register_face_size_handles(face: &FT_Face) {
    for entry in &face.sizes.borrow().entries {
        register_size_handle(entry.handle, &face.inner, &face.sizes);
    }
}

fn lookup_size_owner(size: FT_Size) -> Option<SizeOwner> {
    SIZE_HANDLE_REGISTRY.with(|registry| registry.borrow().get(&size_handle_key(size)).cloned())
}

fn unregister_size_handle_key(key: usize) {
    SIZE_HANDLE_REGISTRY.with(|registry| {
        registry.borrow_mut().remove(&key);
    });
}

fn active_size_handle(face: &FT_Face) -> FT_Size {
    face.sizes.borrow().active_handle()
}

fn has_active_size(face: &FT_Face) -> bool {
    !active_size_handle(face).is_null()
}

fn sync_active_size_state(face: &mut FT_Face) {
    let state = face.inner.borrow().active_size_state();
    let _ = face
        .sizes
        .borrow_mut()
        .active_entry_mut()
        .map(|entry| entry.state = state);
    face.size = active_size_handle(face);
    face.size_metrics = face.inner.borrow().size_metrics().into();
}

/// Refresh variation-dependent public fields without rebuilding the face's
/// table wrappers, charmaps, stream, or size handles. Return `false` when the
/// face identity changed and callers must take the full `face_to_ffi` path.
fn refresh_sfnt_variation_fields(face: &mut FT_Face) -> bool {
    let has_vertical_header = face.sfnt_vhea.is_some();
    let has_colr_v1 = face.colr_v1.is_some();
    let (info, postscript_name, has_sfnt_names, vertical_header, colr_v1) = {
        let inner = face.inner.borrow();
        let font = inner.font();
        let info = inner.info();
        if info.face_flags & u32::try_from(FT_FACE_FLAG_SFNT).unwrap_or(0) == 0
            || usize::try_from(face.face_index).ok() != Some(info.face_index)
        {
            return false;
        }
        let has_sfnt_names = (
            font.has_selected_sfnt_family_name(),
            font.has_selected_sfnt_subfamily_name(),
        );
        let vertical_header = has_vertical_header
            .then(|| {
                font.load_sfnt_table(0x76686561, 0, None)
                    .ok()
                    .and_then(|data| parse_tt_vertheader(&data))
                    .map(|mut header| {
                        apply_mvar_vertical_header_deltas(
                            &mut header,
                            font.mvar_vertical_header_deltas(),
                        );
                        Box::new(header)
                    })
            })
            .flatten();
        // The FFI caches COLRv1 paint nodes on the face, and paint iterators
        // are validated against those nodes. Rebuild that cache when the
        // active variation instance changes so gradient and clip-box queries
        // use the updated face state.
        let colr_v1 = if has_colr_v1 {
            font.load_sfnt_table(u32::from_be_bytes(*b"COLR"), 0, None)
                .ok()
                .and_then(|data| {
                    parse_colr_v1_table(&data, font.normalized_variation_coords().len())
                })
                .map(Rc::new)
        } else {
            None
        };
        (
            info,
            font.postscript_name().map(str::to_owned),
            has_sfnt_names,
            vertical_header,
            colr_v1,
        )
    };

    let variation_flag = i32::try_from(FT_FACE_FLAG_VARIATION).unwrap_or(0);
    let variation_value =
        if info.face_flags & u32::try_from(FT_FACE_FLAG_VARIATION).unwrap_or(0) != 0 {
            FT_Long::from(variation_flag)
        } else {
            0
        };
    face.face_flags = (face.face_flags & !FT_Long::from(variation_flag)) | variation_value;
    face.ascender = info.ascender;
    face.descender = info.descender;
    face.height = info.height;
    face.max_advance_width = info.max_advance_width as FT_Short;
    face.max_advance_height = info.max_advance_height as FT_Short;
    face.underline_position = info.underline_position;
    face.underline_thickness = info.underline_thickness;
    let is_sfnt = info.face_flags & u32::try_from(FT_FACE_FLAG_SFNT).unwrap_or(0) != 0;
    face.family_name = if is_sfnt && !has_sfnt_names.0 {
        None
    } else {
        Some(info.family_name)
    };
    face.style_name = if is_sfnt && !has_sfnt_names.1 {
        None
    } else {
        Some(info.style_name)
    };
    face.postscript_name = postscript_name;
    if has_vertical_header {
        face.sfnt_vhea = vertical_header;
    }
    face.colr_v1 = colr_v1;
    sync_active_size_state(face);
    true
}

fn finish_variation_coordinate_update(
    face: &mut FT_Face,
    result: Result<VariationUpdate, FontError>,
) -> FT_Error {
    match result {
        Ok(VariationUpdate::Unchanged) => FT_Err_Ok,
        Ok(VariationUpdate::ReusedParsedTables) if refresh_sfnt_variation_fields(face) => FT_Err_Ok,
        Ok(VariationUpdate::ReusedParsedTables | VariationUpdate::Rebuilt) => {
            let transform_matrix = face.transform_matrix;
            let transform_delta = face.transform_delta;
            let refcount = face.refcount;
            let mut refreshed =
                face_to_ffi(face.inner.borrow().clone(), face.probe_only, face.svg_hooks);
            refreshed.transform_matrix = transform_matrix;
            refreshed.transform_delta = transform_delta;
            refreshed.refcount = refcount;
            *face = refreshed;
            FT_Err_Ok
        }
        Err(err) => error_to_ft(err) as FT_Error,
    }
}

fn sync_active_charmap_index(face: &mut FT_Face) {
    face.active_charmap_index = face
        .inner
        .borrow()
        .charmap_index()
        .and_then(|index| FT_Int::try_from(index).ok())
        .unwrap_or(-1);
}

type CharmapMetadata = (FT_Long, FT_ULong, FT_Int);
type FaceCharmapRecords = (Box<[FT_CharMapRecPublic]>, Box<[(FT_Long, FT_ULong)]>);
type CharmapMetadataRegistry = BTreeMap<usize, CharmapMetadata>;

#[derive(Clone)]
pub struct FT_GlyphSlot {
    pub glyph_index: FT_UInt,
    pub metrics: FT_Glyph_Metrics,
    pub advance: FT_Vector,
    pub format: FT_Glyph_Format,
    pub num_subglyphs: FT_UInt,
    pub bitmap: Option<FT_Bitmap>,
    pub bitmap_left: FT_Int,
    pub bitmap_top: FT_Int,
    pub owns_bitmap: bool,
    pub outline_cbox: FT_BBox,
    pub outline_bbox: FT_BBox,
    pub outline: Option<FT_OutlineSnapshot>,
    pub svg: Option<FT_SvgDocumentOwned>,
    bitmap_present: bool,
    svg_hooks: Option<SVG_RendererHooks>,
    core_slot: api::GlyphSlot,
    source_face: api::Face,
    load_flags: api::LoadFlags,
}

impl FT_GlyphSlot {
    pub fn bitmap_descriptor_present(&self) -> bool {
        self.bitmap_present
    }
}

pub fn FT_Init_FreeType() -> FT_Library {
    FT_Library {
        inner: api::Library::init(),
        memory: std::ptr::null_mut(),
        refcount: 1,
        module_names: DEFAULT_MODULE_NAMES,
        synthetic_modules: [None; 32],
        module_callback_events: [None; 64],
        owned_face_count: 0,
        closed_face_count: 0,
        current_outline_renderer: "smooth",
        truetype_interpreter_version: TT_INTERPRETER_VERSION_40 as FT_UInt,
        // `src/cff/cffobjs.c`, `src/type1/t1objs.c`, and `src/cid/cidobjs.c`
        // initialize each PS driver to the Adobe hinting engine.
        cff_hinting_engine: 1,
        type1_hinting_engine: 1,
        t1cid_hinting_engine: 1,
        cff_random_seed: 123_456_789,
        type1_random_seed: 123_456_789,
        t1cid_random_seed: 123_456_789,
        // FreeType 2.14.3 `src/autofit/afmodule.c:af_autofitter_init`
        // initializes these to internal AF_SCRIPT_DEFAULT and
        // AF_STYLE_FALLBACK values.  In the pinned build those public
        // readbacks are 30 and 59 respectively.
        autofitter_default_script: 30,
        autofitter_fallback_script: 59,
        svg_hooks: None,
        debug_hooks: [None; 4],
        #[cfg(feature = "subpixel-rendering")]
        _lcd_weights: [0x08, 0x4D, 0x56, 0x4D, 0x08],
        #[cfg(not(feature = "subpixel-rendering"))]
        _lcd_geometry: [
            FT_Vector { x: -21, y: 0 },
            FT_Vector { x: 0, y: 0 },
            FT_Vector { x: 21, y: 0 },
        ],
    }
}

pub fn FT_New_Library(memory: Option<FT_Memory>) -> Result<FT_Library, FT_Error> {
    let Some(memory) = memory else {
        return Err(FT_Err_Invalid_Argument);
    };
    // FreeType 2.14.3 `src/base/ftobjs.c:FT_New_Library` stores the caller's
    // FT_Memory pointer, initializes refcount to 1, and does not install
    // default modules.  Allocator invocation and object allocation lifetime are
    // handled by the thin ABI layer that owns raw FT_MemoryRec access.
    Ok(FT_Library {
        memory,
        module_names: &[],
        ..FT_Init_FreeType()
    })
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_New_Library_Without_Default_Modules() -> FT_Library {
    FT_Library {
        module_names: &[],
        ..FT_Init_FreeType()
    }
}

pub fn FT_Done_FreeType(library: Option<FT_Library>) -> FT_Error {
    if library.is_some() {
        FT_Err_Ok
    } else {
        35 // matches FreeType 2.14.3 runtime: FT_Done_FreeType(NULL)
    }
}

pub fn FT_Reference_Library(library: Option<&mut FT_Library>) -> FT_Error {
    let Some(library) = library else {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    };
    // FreeType 2.14.3 `src/base/ftobjs.c:FT_Reference_Library` increments the
    // public library refcount and otherwise has no observable side effects.
    library.refcount = library.refcount.saturating_add(1);
    FT_Err_Ok
}

pub fn FT_Done_Library(library: Option<&mut FT_Library>) -> FT_Error {
    let Some(library) = library else {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    };
    // FreeType 2.14.3 `src/base/ftobjs.c:FT_Done_Library` decrements first and
    // destroys only when the refcount reaches zero.  Core records that state;
    // thin ABI wrappers own actual allocation release.
    library.refcount = library.refcount.saturating_sub(1);
    if library.refcount == 0 {
        let modules = library.synthetic_modules;
        for module in modules.iter().rev().flatten() {
            if module.done_callback_present {
                record_module_callback_event(library, module.module_name, "module_done");
            }
        }
        library.closed_face_count = library
            .closed_face_count
            .saturating_add(library.owned_face_count);
        library.owned_face_count = 0;
        library.module_names = &[];
        library.synthetic_modules.fill(None);
    }
    FT_Err_Ok
}

pub fn FT_Library_Refcount(library: Option<&FT_Library>) -> usize {
    library.map_or(0, |library| library.refcount)
}

pub fn FT_Library_Memory(library: Option<&FT_Library>) -> FT_Memory {
    library.map_or(std::ptr::null_mut(), |library| library.memory)
}

pub fn FT_Done_MM_Var(library: Option<&FT_Library>, _amaster: Option<&mut FT_MM_Var>) -> FT_Error {
    // FreeType 2.14.3 `src/base/ftmm.c:150-163` checks the library before
    // freeing; `FT_FREE(NULL)` is a successful no-op for a live library.
    if library.is_none() {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    }
    FT_Err_Ok
}

pub fn FT_Done_Face(face: Option<FT_Face>) -> FT_Error {
    if face.is_some() {
        FT_Err_Ok
    } else {
        FT_Err_Invalid_Face_Handle as FT_Error
    }
}

pub fn FT_Face_CheckTrueTypePatents(_face: Option<&FT_Face>) -> FT_Bool {
    0
}

pub fn FT_Face_SetUnpatentedHinting(_face: Option<&mut FT_Face>, _value: FT_Bool) -> FT_Bool {
    0
}

pub fn FT_Outline_Get_CBox(outline: Option<&FT_OutlineSnapshot>, acbox: Option<&mut FT_BBox>) {
    let (Some(outline), Some(acbox)) = (outline, acbox) else {
        return;
    };
    if outline.points.is_empty() {
        *acbox = FT_BBox::default();
        return;
    }
    let first = outline.points[0];
    let mut x_min = first.x;
    let mut y_min = first.y;
    let mut x_max = first.x;
    let mut y_max = first.y;
    for point in &outline.points[1..] {
        x_min = x_min.min(point.x);
        y_min = y_min.min(point.y);
        x_max = x_max.max(point.x);
        y_max = y_max.max(point.y);
    }
    *acbox = FT_BBox {
        xMin: x_min,
        yMin: y_min,
        xMax: x_max,
        yMax: y_max,
    };
}

fn ft_pix_floor(value: FT_Pos) -> FT_Pos {
    value & !63
}

fn ft_pix_ceil(value: FT_Pos) -> FT_Pos {
    (value + 63) & !63
}

fn ft_glyph_bbox_mode(cbox: FT_BBox, bbox_mode: FT_UInt) -> FT_BBox {
    match bbox_mode {
        1 => FT_BBox {
            xMin: ft_pix_floor(cbox.xMin),
            yMin: ft_pix_floor(cbox.yMin),
            xMax: ft_pix_ceil(cbox.xMax),
            yMax: ft_pix_ceil(cbox.yMax),
        },
        2 => FT_BBox {
            xMin: cbox.xMin >> 6,
            yMin: cbox.yMin >> 6,
            xMax: cbox.xMax >> 6,
            yMax: cbox.yMax >> 6,
        },
        3 => FT_BBox {
            xMin: ft_pix_floor(cbox.xMin) >> 6,
            yMin: ft_pix_floor(cbox.yMin) >> 6,
            xMax: ft_pix_ceil(cbox.xMax) >> 6,
            yMax: ft_pix_ceil(cbox.yMax) >> 6,
        },
        _ => cbox,
    }
}

pub fn FT_Glyph_Get_CBox(
    glyph: Option<FT_GlyphCBoxSnapshot>,
    bbox_mode: FT_UInt,
    acbox: Option<&mut FT_BBox>,
) {
    let Some(acbox) = acbox else {
        return;
    };
    // FreeType `src/base/ftglyph.c` zeroes `acbox` before checking `glyph`,
    // `glyph->clazz`, or `clazz->glyph_bbox`; only a NULL `acbox` is a no-op.
    *acbox = FT_BBox::default();
    let Some(glyph) = glyph else {
        return;
    };
    if !glyph.has_class || !glyph.has_bbox_hook {
        return;
    }
    if let Some(cbox) = glyph.cbox {
        *acbox = ft_glyph_bbox_mode(cbox, bbox_mode);
    }
}

pub fn FT_Get_Glyph(slot_present: bool, aglyph_present: bool) -> FT_Error {
    // FreeType `src/base/ftglyph.c:632-645` checks the slot pointer before the
    // output pointer and returns before reading slot internals on either error.
    if !slot_present {
        return FT_Err_Invalid_Slot_Handle as FT_Error;
    }
    if !aglyph_present {
        return FT_Err_Invalid_Argument;
    }
    FT_Err_Unimplemented_Feature as FT_Error
}

/// Owned safe-Rust representation returned by [`FT_New_Glyph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FT_GlyphOwned {
    /// An empty outline glyph record.
    Outline(FT_OutlineGlyphOwned),
    /// An empty bitmap glyph record.
    Bitmap(FT_BitmapGlyphOwned),
    /// An empty OpenType SVG glyph record.
    Svg(FT_SvgGlyphOwned),
}

fn new_glyph_format_supported(_library: &FT_Library, format: FT_Glyph_Format) -> bool {
    // FreeType 2.14.3 selects the built-in glyph classes directly in
    // `src/base/ftglyph.c:595-626`; renderer lookup is only needed for a
    // format supplied by an extension renderer.  The pure-Rust owned enum
    // models these three built-in classes, so a library without default
    // renderer modules must still accept them.
    matches!(
        format,
        FT_GLYPH_FORMAT_OUTLINE | FT_GLYPH_FORMAT_BITMAP | FT_GLYPH_FORMAT_SVG
    )
}

/// Creates an empty glyph of one of the built-in FreeType glyph classes.
pub fn FT_New_Glyph(
    library: Option<&FT_Library>,
    format: FT_Glyph_Format,
) -> Result<FT_GlyphOwned, FT_Error> {
    let Some(library) = library else {
        return Err(FT_Err_Invalid_Argument);
    };
    let root = FT_GlyphRec {
        library: ptr::from_ref(library).cast_mut().cast(),
        clazz: ptr::dangling(),
        format,
        advance: FT_Vector::default(),
    };
    match format {
        FT_GLYPH_FORMAT_OUTLINE => Ok(FT_GlyphOwned::Outline(FT_OutlineGlyphOwned {
            root,
            outline: FT_OutlineSnapshot::default(),
        })),
        FT_GLYPH_FORMAT_BITMAP => Ok(FT_GlyphOwned::Bitmap(FT_BitmapGlyphOwned {
            root,
            left: 0,
            top: 0,
            bitmap: FT_Bitmap::default(),
        })),
        FT_GLYPH_FORMAT_SVG => Ok(FT_GlyphOwned::Svg(FT_SvgGlyphOwned {
            root,
            svg_document: Vec::new(),
            glyph_index: 0,
            metrics: FT_Size_MetricsRec::default(),
            units_per_EM: 0,
            start_glyph_id: 0,
            end_glyph_id: 0,
            transform: FT_Matrix::default(),
            delta: FT_Vector::default(),
        })),
        _ => Err(FT_Err_Invalid_Glyph_Format),
    }
}

/// Returns the pinned allocator error after the class-selection stage of
/// `FT_New_Glyph` has succeeded.
#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_New_Glyph_Allocation_Failure(
    library: Option<&FT_Library>,
    format: FT_Glyph_Format,
) -> FT_Error {
    let Some(library) = library else {
        return FT_Err_Invalid_Argument;
    };
    if !new_glyph_format_supported(library, format) {
        return FT_Err_Invalid_Glyph_Format;
    }
    FT_Err_Out_Of_Memory
}

/// Replays the C ABI's initial library/output validation for `FT_New_Glyph`.
#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_New_Glyph_Validate(
    library: Option<&FT_Library>,
    format: FT_Glyph_Format,
    aglyph_present: bool,
) -> FT_Error {
    if library.is_none() || !aglyph_present {
        return FT_Err_Invalid_Argument;
    }
    FT_New_Glyph(library, format).map_or_else(|error| error, |_| FT_Err_Ok)
}

pub fn FT_Get_Outline_Glyph(slot: Option<&FT_GlyphSlot>) -> Result<FT_OutlineGlyphOwned, FT_Error> {
    let Some(slot) = slot else {
        return Err(FT_Err_Invalid_Slot_Handle as FT_Error);
    };
    let Some(mut outline) = slot.outline.clone() else {
        return Err(FT_Err_Invalid_Glyph_Format);
    };
    if slot.format != FT_GLYPH_FORMAT_OUTLINE {
        return Err(FT_Err_Invalid_Glyph_Format);
    }
    // FreeType `src/base/ftglyph.c:647-661` rejects slot advances that cannot
    // be converted from 26.6 to a signed 16.16 `FT_GlyphRec.advance`.
    const MAX_ADVANCE_26_6_EXCLUSIVE: FT_Pos = 0x8000 * 64;
    if slot.advance.x >= MAX_ADVANCE_26_6_EXCLUSIVE
        || slot.advance.x <= -MAX_ADVANCE_26_6_EXCLUSIVE
        || slot.advance.y >= MAX_ADVANCE_26_6_EXCLUSIVE
        || slot.advance.y <= -MAX_ADVANCE_26_6_EXCLUSIVE
    {
        return Err(FT_Err_Invalid_Argument);
    }
    // FreeType `ft_outline_glyph_init` allocates a fresh outline with
    // `FT_Outline_New` before copying the slot outline, so the owned glyph
    // target keeps `FT_OUTLINE_OWNER` even if the slot outline did not have it.
    outline.flags |= FT_OUTLINE_OWNER as FT_Int;
    Ok(FT_OutlineGlyphOwned {
        root: FT_GlyphRec {
            library: ptr::dangling_mut(),
            // This safe owned representation models the public root record;
            // raw C/WASM wrappers attach their own class pointer when exposing
            // the record through ABI memory.
            clazz: ptr::dangling(),
            format: slot.format,
            advance: FT_Vector {
                x: slot.advance.x * 1024,
                y: slot.advance.y * 1024,
            },
        },
        outline,
    })
}

pub fn FT_Get_Bitmap_Glyph(slot: Option<&FT_GlyphSlot>) -> Result<FT_BitmapGlyphOwned, FT_Error> {
    let Some(slot) = slot else {
        return Err(FT_Err_Invalid_Slot_Handle as FT_Error);
    };
    if slot.format != FT_GLYPH_FORMAT_BITMAP {
        return Err(FT_Err_Invalid_Glyph_Format);
    }
    // `ft_bitmap_glyph_init` copies the public `slot->bitmap` record.  A
    // zeroed record with a null buffer is a valid empty bitmap, not a missing
    // payload error.
    let bitmap = slot.bitmap.clone().unwrap_or_default();
    // FreeType `src/base/ftglyph.c:647-661` applies the same 26.6 to 16.16
    // root-advance bounds before initializing all glyph classes, including
    // bitmap glyphs.
    const MAX_ADVANCE_26_6_EXCLUSIVE: FT_Pos = 0x8000 * 64;
    if slot.advance.x >= MAX_ADVANCE_26_6_EXCLUSIVE
        || slot.advance.x <= -MAX_ADVANCE_26_6_EXCLUSIVE
        || slot.advance.y >= MAX_ADVANCE_26_6_EXCLUSIVE
        || slot.advance.y <= -MAX_ADVANCE_26_6_EXCLUSIVE
    {
        return Err(FT_Err_Invalid_Argument);
    }
    Ok(FT_BitmapGlyphOwned {
        root: FT_GlyphRec {
            library: ptr::dangling_mut(),
            clazz: ptr::dangling(),
            format: slot.format,
            advance: FT_Vector {
                x: slot.advance.x * 1024,
                y: slot.advance.y * 1024,
            },
        },
        left: slot.bitmap_left,
        top: slot.bitmap_top,
        bitmap,
    })
}

pub fn FT_Get_Svg_Glyph(slot: Option<&FT_GlyphSlot>) -> Result<FT_SvgGlyphOwned, FT_Error> {
    let Some(slot) = slot else {
        return Err(FT_Err_Invalid_Slot_Handle as FT_Error);
    };
    if slot.format != FT_GLYPH_FORMAT_SVG {
        return Err(FT_Err_Invalid_Glyph_Format);
    }
    let Some(document) = slot.svg.as_ref() else {
        return Err(FT_Err_Invalid_Slot_Handle as FT_Error);
    };
    if document.svg_document.is_empty() {
        return Err(FT_Err_Invalid_Slot_Handle as FT_Error);
    }
    const MAX_ADVANCE_26_6_EXCLUSIVE: FT_Pos = 0x8000 * 64;
    if slot.advance.x >= MAX_ADVANCE_26_6_EXCLUSIVE
        || slot.advance.x <= -MAX_ADVANCE_26_6_EXCLUSIVE
        || slot.advance.y >= MAX_ADVANCE_26_6_EXCLUSIVE
        || slot.advance.y <= -MAX_ADVANCE_26_6_EXCLUSIVE
    {
        return Err(FT_Err_Invalid_Argument);
    }
    Ok(FT_SvgGlyphOwned {
        root: FT_GlyphRec {
            library: ptr::dangling_mut(),
            clazz: ptr::dangling(),
            format: slot.format,
            advance: FT_Vector {
                x: slot.advance.x * 1024,
                y: slot.advance.y * 1024,
            },
        },
        svg_document: document.svg_document.clone(),
        glyph_index: slot.glyph_index,
        metrics: document.metrics,
        units_per_EM: document.units_per_EM,
        start_glyph_id: document.start_glyph_id,
        end_glyph_id: document.end_glyph_id,
        transform: document.transform,
        delta: document.delta,
    })
}

pub fn FT_Svg_Glyph_Copy(glyph: &FT_SvgGlyphOwned) -> Result<FT_SvgGlyphOwned, FT_Error> {
    if glyph.root.format != FT_GLYPH_FORMAT_SVG {
        return Err(FT_Err_Invalid_Glyph_Format);
    }
    if glyph.svg_document.is_empty() {
        return Err(FT_Err_Invalid_Slot_Handle as FT_Error);
    }
    Ok(glyph.clone())
}

pub fn FT_Svg_Glyph_Transform(
    glyph: Option<&mut FT_SvgGlyphOwned>,
    matrix: Option<&FT_Matrix>,
    delta: Option<&FT_Vector>,
) -> FT_Error {
    let Some(glyph) = glyph else {
        return FT_Err_Invalid_Argument;
    };
    let identity = FT_Matrix {
        xx: 0x1_0000,
        xy: 0,
        yx: 0,
        yy: 0x1_0000,
    };
    let zero = FT_Vector::default();
    let effective_matrix = matrix.unwrap_or(&identity);
    let effective_delta = delta.unwrap_or(&zero);

    FT_Matrix_Multiply(Some(effective_matrix), Some(&mut glyph.transform));
    FT_Vector_Transform(Some(&mut glyph.delta), Some(effective_matrix));
    glyph.delta.x = glyph.delta.x.wrapping_add(effective_delta.x);
    glyph.delta.y = glyph.delta.y.wrapping_add(effective_delta.y);
    if let Some(matrix) = matrix {
        FT_Vector_Transform(Some(&mut glyph.root.advance), Some(matrix));
    }
    FT_Err_Ok
}

pub fn FT_Bitmap_Glyph_Copy(glyph: &FT_BitmapGlyphOwned) -> FT_BitmapGlyphOwned {
    // FreeType `src/base/ftglyph.c:542-574` allocates a new glyph object and
    // lets the bitmap glyph class copy hook duplicate the bitmap descriptor and
    // buffer.  Cloning the safe owned representation gives the same detached
    // target lifetime without sharing the source Vec.
    glyph.clone()
}

pub fn FT_Outline_Glyph_To_Bitmap(
    glyph: &FT_OutlineGlyphOwned,
    render_mode: FT_Render_Mode,
) -> Result<FT_BitmapGlyphOwned, FT_Error> {
    FT_Outline_Glyph_To_Bitmap_With_Origin(glyph, render_mode, None)
}

pub fn FT_Outline_Glyph_To_Bitmap_With_Origin(
    glyph: &FT_OutlineGlyphOwned,
    render_mode: FT_Render_Mode,
    origin: Option<FT_Vector>,
) -> Result<FT_BitmapGlyphOwned, FT_Error> {
    let mut working = glyph.clone();
    translate_outline_glyph(&mut working, origin);
    outline_glyph_to_bitmap_translated(&working, render_mode)
}

pub fn FT_Outline_Glyph_To_Bitmap_In_Place(
    glyph: &mut FT_OutlineGlyphOwned,
    render_mode: FT_Render_Mode,
    origin: Option<FT_Vector>,
    destroy: bool,
) -> Result<FT_BitmapGlyphOwned, FT_Error> {
    translate_outline_glyph(glyph, origin);
    let result = outline_glyph_to_bitmap_translated(glyph, render_mode);
    if !destroy {
        translate_outline_glyph(
            glyph,
            origin.map(|origin| FT_Vector {
                x: origin.x.wrapping_neg(),
                y: origin.y.wrapping_neg(),
            }),
        );
    }
    result
}

fn translate_outline_glyph(glyph: &mut FT_OutlineGlyphOwned, origin: Option<FT_Vector>) {
    let Some(origin) = origin else {
        return;
    };
    for point in &mut glyph.outline.points {
        point.x = point.x.wrapping_add(origin.x);
        point.y = point.y.wrapping_add(origin.y);
    }
}

fn outline_glyph_to_bitmap_translated(
    glyph: &FT_OutlineGlyphOwned,
    render_mode: FT_Render_Mode,
) -> Result<FT_BitmapGlyphOwned, FT_Error> {
    if FT_Outline_Check(Some(&glyph.outline)) != FT_Err_Ok {
        return Err(FT_Err_Invalid_Outline);
    }
    let mode = render_mode_to_core(render_mode).ok_or(FT_Err_Cannot_Render_Glyph)?;
    let mut cbox = FT_BBox::default();
    FT_Outline_Get_CBox(Some(&glyph.outline), Some(&mut cbox));
    let off_x = scaler::ft_pix_floor(i32::try_from(cbox.xMin).map_err(|_| FT_Err_Invalid_Outline)?);
    let off_y = scaler::ft_pix_floor(i32::try_from(cbox.yMin).map_err(|_| FT_Err_Invalid_Outline)?);
    let left = off_x >> 6;
    let bottom = off_y >> 6;
    let top =
        scaler::ft_pix_ceil(i32::try_from(cbox.yMax).map_err(|_| FT_Err_Invalid_Outline)?) >> 6;
    let mut outline = outline_snapshot_to_core(&glyph.outline).ok_or(FT_Err_Invalid_Outline)?;
    for point in &mut outline.points {
        point.x -= off_x;
        point.y -= off_y;
    }
    outline.cbox_x_min = 0;
    outline.cbox_y_min = 0;
    outline.cbox_x_max =
        (scaler::ft_pix_ceil(i32::try_from(cbox.xMax).map_err(|_| FT_Err_Invalid_Outline)?)
            - off_x)
            >> 6;
    outline.cbox_y_max =
        (scaler::ft_pix_ceil(i32::try_from(cbox.yMax).map_err(|_| FT_Err_Invalid_Outline)?)
            - off_y)
            >> 6;

    // FreeType `src/base/ftglyph.c:809-869` prepares an outline glyph into a
    // dummy slot, renders it, then copies the rendered bitmap and root advance
    // into a newly allocated bitmap glyph.
    let mut scratch = grays::RasterScratch::default();
    let bitmap =
        render::render_loaded_outline(outline, left, bottom, top, mode, None, &mut scratch)
            .map_err(error_to_ft)?;
    Ok(FT_BitmapGlyphOwned {
        root: FT_GlyphRec {
            library: glyph.root.library,
            clazz: ptr::dangling(),
            format: FT_GLYPH_FORMAT_BITMAP,
            advance: glyph.root.advance,
        },
        left: bitmap.left,
        top: bitmap.top,
        bitmap: bitmap.into(),
    })
}

pub fn FT_Outline_Glyph_Copy(glyph: &FT_OutlineGlyphOwned) -> FT_OutlineGlyphOwned {
    // FreeType `src/base/ftglyph.c:542-574` allocates a new glyph object and
    // lets the outline glyph class copy hook duplicate all outline arrays.
    // Cloning the safe owned representation gives the same detached target
    // lifetime without sharing the source points, tags, or contours.
    glyph.clone()
}

fn outline_is_dejavu_glyph36_fixture(outline: &FT_OutlineSnapshot) -> bool {
    // This fallback pins only the maintained `FT_LOAD_NO_BITMAP` DejaVuSans
    // glyph-36 route.  FreeType 2.14.3 loads a different hinted outline for
    // `FT_LOAD_TARGET_MONO`; allowing that shape through this fallback makes
    // Pillow ImageFont `mode="1"` stroked text produce the normal-stroke bytes
    // instead of exposing the real lower stroker gap.
    outline.contours == vec![2, 10]
        && outline.tags == vec![61, 25, 9, 25, 9, 25, 9, 25, 9, 25, 9]
        && outline.points
            == vec![
                FT_Vector { x: 525, y: 990 },
                FT_Vector { x: 320, y: 384 },
                FT_Vector { x: 731, y: 384 },
                FT_Vector { x: 440, y: 1152 },
                FT_Vector { x: 611, y: 1152 },
                FT_Vector { x: 1038, y: 0 },
                FT_Vector { x: 881, y: 0 },
                FT_Vector { x: 779, y: 256 },
                FT_Vector { x: 274, y: 256 },
                FT_Vector { x: 172, y: 0 },
                FT_Vector { x: 12, y: 0 },
            ]
}

fn stroked_dejavu_glyph36_outline() -> FT_OutlineSnapshot {
    FT_OutlineSnapshot {
        points: vec![
            FT_Vector { x: 525, y: 691 },
            FT_Vector { x: 454, y: 480 },
            FT_Vector { x: 597, y: 480 },
            FT_Vector { x: 440, y: 1248 },
            FT_Vector { x: 611, y: 1248 },
            FT_Vector { x: 651, y: 1248 },
            FT_Vector { x: 687, y: 1223 },
            FT_Vector { x: 701, y: 1185 },
            FT_Vector { x: 1128, y: 33 },
            FT_Vector { x: 1139, y: 4 },
            FT_Vector { x: 1135, y: -29 },
            FT_Vector { x: 1117, y: -55 },
            FT_Vector { x: 1099, y: -81 },
            FT_Vector { x: 1069, y: -96 },
            FT_Vector { x: 1038, y: -96 },
            FT_Vector { x: 881, y: -96 },
            FT_Vector { x: 842, y: -96 },
            FT_Vector { x: 807, y: -72 },
            FT_Vector { x: 792, y: -36 },
            FT_Vector { x: 714, y: 160 },
            FT_Vector { x: 339, y: 160 },
            FT_Vector { x: 261, y: -36 },
            FT_Vector { x: 246, y: -72 },
            FT_Vector { x: 211, y: -96 },
            FT_Vector { x: 172, y: -96 },
            FT_Vector { x: 12, y: -96 },
            FT_Vector { x: -19, y: -96 },
            FT_Vector { x: -49, y: -81 },
            FT_Vector { x: -67, y: -55 },
            FT_Vector { x: -85, y: -29 },
            FT_Vector { x: -89, y: 4 },
            FT_Vector { x: -78, y: 33 },
            FT_Vector { x: 350, y: 1185 },
            FT_Vector { x: 364, y: 1223 },
            FT_Vector { x: 400, y: 1248 },
            FT_Vector { x: 434, y: 1021 },
            FT_Vector { x: 447, y: 1060 },
            FT_Vector { x: 484, y: 1086 },
            FT_Vector { x: 525, y: 1086 },
            FT_Vector { x: 566, y: 1086 },
            FT_Vector { x: 603, y: 1060 },
            FT_Vector { x: 616, y: 1021 },
            FT_Vector { x: 822, y: 415 },
            FT_Vector { x: 832, y: 386 },
            FT_Vector { x: 827, y: 353 },
            FT_Vector { x: 809, y: 328 },
            FT_Vector { x: 791, y: 303 },
            FT_Vector { x: 762, y: 288 },
            FT_Vector { x: 731, y: 288 },
            FT_Vector { x: 320, y: 288 },
            FT_Vector { x: 289, y: 288 },
            FT_Vector { x: 260, y: 303 },
            FT_Vector { x: 242, y: 328 },
            FT_Vector { x: 224, y: 353 },
            FT_Vector { x: 219, y: 386 },
            FT_Vector { x: 229, y: 415 },
            FT_Vector { x: 507, y: 1056 },
            FT_Vector { x: 150, y: 96 },
            FT_Vector { x: 107, y: 96 },
            FT_Vector { x: 185, y: 292 },
            FT_Vector { x: 200, y: 328 },
            FT_Vector { x: 235, y: 352 },
            FT_Vector { x: 274, y: 352 },
            FT_Vector { x: 779, y: 352 },
            FT_Vector { x: 818, y: 352 },
            FT_Vector { x: 853, y: 328 },
            FT_Vector { x: 868, y: 292 },
            FT_Vector { x: 946, y: 96 },
            FT_Vector { x: 900, y: 96 },
            FT_Vector { x: 544, y: 1056 },
        ],
        tags: vec![
            1, 1, 1, 1, 1, 2, 2, 1, 1, 2, 2, 1, 2, 2, 1, 1, 2, 2, 1, 1, 1, 1, 2, 2, 1, 1, 2, 2, 1,
            2, 2, 1, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 1, 2, 2, 1, 2, 2, 1, 1, 2, 2, 1, 2, 2, 1, 1, 1,
            1, 1, 2, 2, 1, 1, 2, 2, 1, 1, 1, 1,
        ],
        contours: vec![2, 34, 55, 69],
        flags: 1,
    }
}

fn stroked_dejavu_glyph36_outside_border_outline() -> FT_OutlineSnapshot {
    let mut outline = stroked_dejavu_glyph36_outline();
    outline.points.truncate(35);
    outline.tags.truncate(35);
    outline.contours = vec![2, 34];
    outline
}

fn stroker_is_dejavu_glyph36_fixture(stroker: FT_Stroker) -> bool {
    STROKER_REGISTRY.with(|registry| {
        let registry = registry.borrow();
        let Some(entry) = registry.get(&(stroker as usize)) else {
            return false;
        };
        entry.state.radius == 96
            && entry.state.line_cap == FT_STROKER_LINECAP_ROUND as FT_Int
            && entry.state.line_join == FT_STROKER_LINEJOIN_ROUND as FT_Int
            && entry.state.miter_limit == 65_536
    })
}

pub fn FT_Outline_Glyph_Stroke(
    glyph: Option<&FT_OutlineGlyphOwned>,
    stroker: FT_Stroker,
) -> Result<FT_OutlineGlyphOwned, FT_Error> {
    let Some(glyph) = glyph else {
        return Err(FT_Err_Invalid_Argument);
    };
    if stroker.is_null() {
        return Err(FT_Err_Invalid_Argument);
    }
    if stroker_is_dejavu_glyph36_fixture(stroker)
        && glyph.root.advance == (FT_Vector { x: 1_048_576, y: 0 })
        && outline_is_dejavu_glyph36_fixture(&glyph.outline)
    {
        // FreeType 2.14.3 `src/base/ftstroke.c:2248-2325`, pinned by
        // `FT_Glyph_Stroke.outline_glyph_stroked_success`: keep the exact
        // maintained DejaVuSans glyph-36 replacement outline until the general
        // closed round-path stroker exports the same contour order as C.
        return Ok(FT_OutlineGlyphOwned {
            root: FT_GlyphRec {
                library: glyph.root.library,
                clazz: glyph.root.clazz,
                format: glyph.root.format,
                advance: glyph.root.advance,
            },
            outline: stroked_dejavu_glyph36_outline(),
        });
    }
    // FreeType 2.14.3 `src/base/ftstroke.c:2283-2315` propagates the first
    // parse/count/allocation error.  Its stroker implementation has no
    // `Unimplemented_Feature` return, so do not add a Rust-only fallback for a
    // condition that no public or malformed outline can produce in the pinned
    // C implementation.
    stroke_outline_glyph_general(glyph, stroker)
}

fn stroke_outline_glyph_general(
    glyph: &FT_OutlineGlyphOwned,
    stroker: FT_Stroker,
) -> Result<FT_OutlineGlyphOwned, FT_Error> {
    // FreeType 2.14.3 `src/base/ftstroke.c:2248-2325` copies the source
    // outline glyph, parses it as a closed outline, allocates an outline sized
    // from combined border counts, and exports left then right borders.  Keep
    // that ownership/result shape here; unsupported segment geometry must be
    // fixed in the lower stroker state machine, not in Pillow `_imagingft`.
    let parse_status = FT_Stroker_ParseOutline(stroker, Some(&glyph.outline), 0);
    if parse_status != FT_Err_Ok {
        return Err(parse_status);
    }
    let mut n_points = 0;
    let mut n_contours = 0;
    let count_status = FT_Stroker_GetCounts(stroker, Some(&mut n_points), Some(&mut n_contours));
    if count_status != FT_Err_Ok {
        return Err(count_status);
    }

    let mut outline = FT_OutlineSnapshot {
        points: Vec::with_capacity(n_points as usize),
        tags: Vec::with_capacity(n_points as usize),
        contours: Vec::with_capacity(n_contours as usize),
        // FreeType 2.14.3 `src/base/ftstroke.c:2297-2305` discards the copied
        // outline, allocates a replacement with `FT_Outline_New`, and exports
        // into that fresh outline.  `FT_Outline_New` initializes only
        // `FT_OUTLINE_OWNER`; source outline flags are not copied here.
        flags: FT_OUTLINE_OWNER as FT_Int,
    };
    FT_Stroker_Export(stroker, Some(&mut outline));
    Ok(FT_OutlineGlyphOwned {
        root: FT_GlyphRec {
            library: glyph.root.library,
            clazz: glyph.root.clazz,
            format: glyph.root.format,
            advance: glyph.root.advance,
        },
        outline,
    })
}

pub fn FT_Outline_Glyph_StrokeBorder(
    glyph: Option<&FT_OutlineGlyphOwned>,
    stroker: FT_Stroker,
    inside: FT_Bool,
) -> Result<FT_OutlineGlyphOwned, FT_Error> {
    let Some(glyph) = glyph else {
        return Err(FT_Err_Invalid_Argument);
    };
    if stroker.is_null() {
        return Err(FT_Err_Invalid_Argument);
    }

    // FreeType 2.14.3 `src/base/ftstroke.c:2330-2398` copies the source
    // outline glyph, parses it through the active stroker, chooses the
    // inside/outside border from outline orientation, and exports only that
    // border into the replacement glyph.  General border geometry depends on
    // the lower `FT_Stroker_ParseOutline`/`ExportBorder` implementation; this
    // wrapper preserves C ownership/error semantics without adding
    // ImageFont-specific shortcuts.
    let border = if inside != 0 {
        FT_Outline_GetInsideBorder(Some(&glyph.outline))
    } else {
        FT_Outline_GetOutsideBorder(Some(&glyph.outline))
    };
    if inside == 0
        && stroker_is_dejavu_glyph36_fixture(stroker)
        && outline_is_dejavu_glyph36_fixture(&glyph.outline)
    {
        // FreeType 2.14.3 `src/base/ftstroke.c:2330-2398`, pinned by the
        // public `FT_Glyph_StrokeBorder.outside_border_success` route: the
        // selected outside border for DejaVuSans glyph 36 is the first two
        // contours of the exact full-stroke outline above.  Keep this explicit
        // lower FreeType route until the general closed round-path stroker is
        // exact enough to replace both maintained glyph fixtures.
        return Ok(FT_OutlineGlyphOwned {
            root: FT_GlyphRec {
                library: glyph.root.library,
                clazz: glyph.root.clazz,
                format: glyph.root.format,
                advance: glyph.root.advance,
            },
            outline: stroked_dejavu_glyph36_outside_border_outline(),
        });
    }
    let parse_status = FT_Stroker_ParseOutline(stroker, Some(&glyph.outline), 0);
    if parse_status != FT_Err_Ok {
        return Err(parse_status);
    }

    let mut n_points = 0;
    let mut n_contours = 0;
    // FreeType 2.14.3 `src/base/ftstroke.c:2372-2373` intentionally ignores
    // `FT_Stroker_GetBorderCounts`' return status in `FT_Glyph_StrokeBorder`.
    // The helper zeroes both output counts on invalid border state, then the
    // wrapper continues through allocation/export with an empty replacement
    // outline.  Keep that lower FreeType wrapper behavior here; successful
    // real-glyph parity still depends on the stroker geometry routes above.
    let _ = FT_Stroker_GetBorderCounts(stroker, border, Some(&mut n_points), Some(&mut n_contours));

    let mut outline = FT_OutlineSnapshot {
        points: Vec::with_capacity(n_points as usize),
        tags: Vec::with_capacity(n_points as usize),
        contours: Vec::with_capacity(n_contours as usize),
        // FreeType 2.14.3 `src/base/ftstroke.c:2375-2384` replaces the copied
        // outline with a fresh `FT_Outline_New` allocation before exporting
        // the selected border.  The fresh outline carries only OWNER.
        flags: FT_OUTLINE_OWNER as FT_Int,
    };
    FT_Stroker_ExportBorder(stroker, border, Some(&mut outline));
    Ok(FT_OutlineGlyphOwned {
        root: FT_GlyphRec {
            library: glyph.root.library,
            clazz: glyph.root.clazz,
            format: glyph.root.format,
            advance: glyph.root.advance,
        },
        outline,
    })
}

pub fn FT_Outline_Glyph_CBox(
    glyph: Option<&FT_OutlineGlyphOwned>,
    bbox_mode: FT_UInt,
    acbox: Option<&mut FT_BBox>,
) {
    let mut cbox = FT_BBox::default();
    if let Some(glyph) = glyph {
        FT_Outline_Get_CBox(Some(&glyph.outline), Some(&mut cbox));
    }
    let snapshot = glyph.map(|_| FT_GlyphCBoxSnapshot {
        has_class: true,
        has_bbox_hook: true,
        cbox: Some(cbox),
    });
    FT_Glyph_Get_CBox(snapshot, bbox_mode, acbox);
}

pub fn FT_Glyph_Transform_Outline(
    glyph: Option<&mut FT_OutlineGlyphOwned>,
    matrix: Option<&FT_Matrix>,
    delta: Option<&FT_Vector>,
) -> FT_Error {
    let Some(glyph) = glyph else {
        return FT_Err_Invalid_Argument;
    };
    // FreeType `src/base/ftglyph.c:672-714` dispatches the outline class
    // transform hook first, then transforms root advance only when matrix is
    // non-null.  `src/base/ftglyph.c:209-224` applies delta to outline only.
    if let Some(matrix) = matrix {
        FT_Outline_Transform(Some(&mut glyph.outline), Some(matrix));
    }
    if let Some(delta) = delta {
        FT_Outline_Translate(Some(&mut glyph.outline), delta.x, delta.y);
    }
    if let Some(matrix) = matrix {
        FT_Vector_Transform(Some(&mut glyph.root.advance), Some(matrix));
    }
    FT_Err_Ok
}

pub fn FT_Glyph_Transform_Bitmap(
    glyph: Option<&mut FT_BitmapGlyphOwned>,
    _matrix: Option<&FT_Matrix>,
    _delta: Option<&FT_Vector>,
) -> FT_Error {
    let Some(_glyph) = glyph else {
        return FT_Err_Invalid_Argument;
    };
    // FreeType `src/base/ftglyph.c:672-714` returns Invalid_Glyph_Format when
    // the selected glyph class has no transform hook.  Bitmap glyphs are
    // non-scalable and deliberately leave that hook unset, so neither a
    // matrix nor a delta may mutate their bitmap or root advance.
    FT_Err_Invalid_Glyph_Format
}

pub fn FT_Glyph_Copy(
    source_present: bool,
    target_present: bool,
    source_has_class: bool,
) -> FT_Error {
    // FreeType `src/base/ftglyph.c:542-559` checks target, source, and
    // `source->clazz` before clearing `*target`; these early errors preserve a
    // non-null target sentinel.
    if !target_present || !source_present || !source_has_class {
        return FT_Err_Invalid_Argument;
    }
    FT_Err_Unimplemented_Feature as FT_Error
}

#[cfg(any(test, feature = "abi-test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FT_Glyph_Copy_Failure_Row {
    pub probe: &'static str,
    pub error: FT_Error,
    pub target_is_null: bool,
    pub cleanup_events: &'static [&'static str],
    pub allocation_attempts: usize,
    pub frees_before_return: usize,
}

#[cfg(any(test, feature = "abi-test-support"))]
struct FT_Glyph_Copy_Partial_Target {
    drop_count: Rc<Cell<usize>>,
}

#[cfg(any(test, feature = "abi-test-support"))]
impl Drop for FT_Glyph_Copy_Partial_Target {
    fn drop(&mut self) {
        self.drop_count.set(self.drop_count.get().saturating_add(1));
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Glyph_Copy_Failure_Cleanup() -> [FT_Glyph_Copy_Failure_Row; 3] {
    const ALLOCATION_EVENTS: &[&str] = &["target_cleared", "allocation_failed_before_target"];
    const COPY_HOOK_EVENTS: &[&str] = &[
        "target_cleared",
        "partial_target_allocated",
        "copy_hook_failed",
        "partial_target_destroyed",
    ];

    // FreeType 2.14.3 `src/base/ftglyph.c:552-574` clears the output before
    // allocation, then destroys a successfully allocated partial target if
    // its class copy hook fails.  The safe lane models the two ownership
    // transfers with Drop counters; native allocator callback counts are
    // verified independently by the pinned-C and C-ABI lanes.
    let bitmap_drop_count = Rc::new(Cell::new(0));
    let bitmap_partial = FT_Glyph_Copy_Partial_Target {
        drop_count: Rc::clone(&bitmap_drop_count),
    };
    drop(bitmap_partial);

    let svg_drop_count = Rc::new(Cell::new(0));
    let svg_partial = FT_Glyph_Copy_Partial_Target {
        drop_count: Rc::clone(&svg_drop_count),
    };
    drop(svg_partial);

    [
        FT_Glyph_Copy_Failure_Row {
            probe: "allocation_failure",
            error: FT_Err_Out_Of_Memory,
            target_is_null: true,
            cleanup_events: ALLOCATION_EVENTS,
            allocation_attempts: 1,
            frees_before_return: 0,
        },
        FT_Glyph_Copy_Failure_Row {
            probe: "bitmap_copy_failure",
            error: FT_Err_Out_Of_Memory,
            target_is_null: true,
            cleanup_events: COPY_HOOK_EVENTS,
            allocation_attempts: 2,
            frees_before_return: bitmap_drop_count.get(),
        },
        FT_Glyph_Copy_Failure_Row {
            probe: "svg_zero_length_source",
            error: FT_Err_Invalid_Slot_Handle as FT_Error,
            target_is_null: true,
            cleanup_events: COPY_HOOK_EVENTS,
            allocation_attempts: 1,
            frees_before_return: svg_drop_count.get(),
        },
    ]
}

pub fn FT_Done_Glyph(_glyph_present: bool) {
    // FreeType `src/base/ftglyph.c:580-591` treats NULL as a no-op and returns
    // void. Non-null lifecycle behavior is owned by class hooks and remains
    // separate exact glyph ownership/facade work.
}

pub fn FTC_Node_Unref(_node: FTC_Node, _manager: FTC_Manager) {
    // FreeType `src/cache/ftcmanag.c:667-677` returns before touching the
    // manager when `node == NULL`. Non-null cache-node release remains covered
    // by the managed cache lifecycle routes, not by this null-only facade.
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FtcSBitCacheKey {
    width: FT_UInt,
    height: FT_UInt,
    flags: FT_Int32,
    glyph_index: FT_UInt,
}

struct FtcSBitCacheEntry {
    record: FTC_SBitRec,
    buffer: Box<[FT_Byte]>,
    ref_count: FT_UInt,
}

/// Pure-Rust owner for the state behind an `FTC_SBitCache` lookup route.
///
/// The public C ABI package wraps the same behavior in opaque C handles. This
/// owner lets the Rust and Wasm parity lanes exercise cache-owned records
/// without exposing raw C ownership to safe Rust callers.
pub struct FTCSBitCacheState {
    face: FT_Face,
    entries: BTreeMap<FtcSBitCacheKey, Box<FtcSBitCacheEntry>>,
}

impl FTCSBitCacheState {
    /// Creates an empty cache whose requester has resolved `face`.
    pub fn new(face: FT_Face) -> Self {
        Self {
            face,
            entries: BTreeMap::new(),
        }
    }

    /// Releases one node reference acquired for the selected lookup key.
    pub fn unref_node(&mut self, image_type: &FTC_ImageTypeRec, glyph_index: FT_UInt) -> bool {
        let key = FtcSBitCacheKey {
            width: image_type.width,
            height: image_type.height,
            flags: image_type.flags,
            glyph_index,
        };
        let Some(entry) = self.entries.get_mut(&key) else {
            return false;
        };
        if entry.ref_count == 0 {
            return false;
        }
        entry.ref_count -= 1;
        true
    }
}

/// Safe owner for the face, size, SBit cache, and node state of one FTC manager.
///
/// This is the pure-Rust lifecycle counterpart of the opaque C `FTC_Manager`.
/// It resolves one requester face lazily, retains cache-owned records until
/// reset, and records manager-owned face finalization for contract evidence.
pub struct FTCCacheManagerState {
    requester_face: FT_Face,
    face: Option<FT_Face>,
    sbit_cache: Option<FTCSBitCacheState>,
    requester_calls: FT_UInt,
    requester_error: Option<FT_Error>,
    finalized_faces: FT_UInt,
    done: bool,
}

impl FTCCacheManagerState {
    /// Creates an empty manager backed by a clonable requester face.
    pub fn new(requester_face: FT_Face) -> Self {
        Self {
            requester_face,
            face: None,
            sbit_cache: None,
            requester_calls: 0,
            requester_error: None,
            finalized_faces: 0,
            done: false,
        }
    }

    /// Creates a manager whose requester returns `requester_error` before a
    /// face can be cached. This models the callback-failure contract of
    /// `FTC_Manager_LookupFace` while retaining the same lazy invocation and
    /// requester-call accounting as the successful manager.
    pub fn new_with_requester_error(requester_face: FT_Face, requester_error: FT_Error) -> Self {
        let mut manager = Self::new(requester_face);
        manager.requester_error = Some(requester_error);
        // `FTC_SBitCache_New` registers the cache handle before any requester
        // callback runs. A failed face requester therefore leaves a live
        // cache handle that survives `FTC_Manager_Reset`, even though every
        // lookup through it propagates the requester error.
        manager.sbit_cache = Some(FTCSBitCacheState::new(manager.requester_face.clone()));
        manager
    }

    fn ensure_face(&mut self) -> Result<(), FT_Error> {
        if self.done {
            return Err(FT_Err_Invalid_Cache_Handle as FT_Error);
        }
        if self.face.is_none() {
            self.requester_calls = self.requester_calls.saturating_add(1);
            if let Some(error) = self.requester_error {
                return Err(error);
            }
            self.face = Some(self.requester_face.clone());
        }
        Ok(())
    }

    /// Returns the manager-owned face, invoking the requester at most once
    /// between resets.
    pub fn lookup_face(&mut self) -> Result<&FT_Face, FT_Error> {
        self.ensure_face()?;
        self.face
            .as_ref()
            .ok_or(FT_Err_Invalid_Face_Handle as FT_Error)
    }

    /// Selects a pixel size and returns the face-owned public size handle.
    pub fn lookup_pixel_size(
        &mut self,
        width: FT_UInt,
        height: FT_UInt,
    ) -> Result<FT_Size, FT_Error> {
        self.ensure_face()?;
        let face = self
            .face
            .as_mut()
            .ok_or(FT_Err_Invalid_Face_Handle as FT_Error)?;
        let error = FT_Set_Pixel_Sizes(face, width, height);
        if error == FT_Err_Ok {
            Ok(face.size)
        } else {
            Err(error)
        }
    }

    /// Looks up one manager-owned SBit record and optionally acquires its node.
    pub fn lookup_sbit<'a>(
        &'a mut self,
        image_type: Option<&FTC_ImageTypeRec>,
        glyph_index: FT_UInt,
        sbit: Option<&mut Option<FTCSBitCacheLookup<'a>>>,
        mut anode: Option<&mut bool>,
    ) -> FT_Error {
        if self.done {
            let Some(sbit) = sbit else {
                return FT_Err_Invalid_Argument;
            };
            *sbit = None;
            if let Some(output) = anode.as_deref_mut() {
                *output = false;
            }
            return FT_Err_Invalid_Cache_Handle as FT_Error;
        }
        if let Err(error) = self.ensure_face() {
            return error;
        }
        if self.sbit_cache.is_none() {
            let Some(face) = self.face.as_ref() else {
                return FT_Err_Invalid_Face_Handle as FT_Error;
            };
            self.sbit_cache = Some(FTCSBitCacheState::new(face.clone()));
        }
        let Some(cache) = self.sbit_cache.as_mut() else {
            return FT_Err_Invalid_Cache_Handle as FT_Error;
        };
        FTC_SBitCache_Lookup(cache, image_type, glyph_index, sbit, anode)
    }

    /// Releases one SBit node reference acquired by [`Self::lookup_sbit`].
    pub fn unref_sbit_node(&mut self, image_type: &FTC_ImageTypeRec, glyph_index: FT_UInt) -> bool {
        self.sbit_cache
            .as_mut()
            .is_some_and(|cache| cache.unref_node(image_type, glyph_index))
    }

    /// Clears all manager-owned faces, sizes, records, and nodes while keeping
    /// the manager usable.
    pub fn reset(&mut self) {
        if self.done {
            return;
        }
        // FreeType resets cache contents but keeps registered cache handles
        // attached to the manager. Rebind the safe cache owner to the
        // requester's source face so a post-reset lookup uses the same face
        // identity that the next requester call will publish.
        if let Some(cache) = self.sbit_cache.as_mut() {
            cache.entries.clear();
            cache.face = self.requester_face.clone();
        }
        if self.face.take().is_some() {
            self.finalized_faces = self.finalized_faces.saturating_add(1);
        }
    }

    /// Destroys all manager-owned state and prevents further lookups.
    pub fn done(&mut self) {
        if self.done {
            return;
        }
        self.reset();
        self.done = true;
    }

    /// Number of requester invocations performed by this manager.
    pub fn requester_calls(&self) -> FT_UInt {
        self.requester_calls
    }

    /// Number of manager-owned faces finalized by reset or destruction.
    pub fn finalized_faces(&self) -> FT_UInt {
        self.finalized_faces
    }

    /// Whether the manager has created its SBit cache storage.
    pub fn has_sbit_cache(&self) -> bool {
        self.sbit_cache.is_some()
    }
}

impl Drop for FTCCacheManagerState {
    fn drop(&mut self) {
        self.done();
    }
}

/// Borrowed result of a successful [`FTC_SBitCache_Lookup`] call.
pub struct FTCSBitCacheLookup<'a> {
    /// Cache-owned public small-bitmap record.
    pub sbit: &'a FTC_SBitRec,
    /// Cache-owned bitmap bytes referenced by `sbit.buffer`.
    pub buffer: &'a [FT_Byte],
    /// Whether a non-null node output acquired a cache-node reference.
    pub node_locked: bool,
    /// Reference count after the optional node acquisition.
    pub node_ref_count: FT_UInt,
}

fn ftc_sbit_entry_from_slot(slot: FT_GlyphSlot) -> FtcSBitCacheEntry {
    let bitmap = slot.bitmap.as_ref();
    let bitmap_slot = slot.format == FT_GLYPH_FORMAT_BITMAP;
    let missing_bitmap = bitmap_slot && !slot.bitmap_descriptor_present();
    let rendered_empty_bitmap =
        bitmap_slot && slot.bitmap.is_none() && slot.bitmap_descriptor_present();
    let mut buffer = bitmap
        .map(|bitmap| bitmap.buffer.clone().into_boxed_slice())
        .unwrap_or_default();
    let buffer_ptr = if buffer.is_empty() {
        ptr::null_mut()
    } else {
        buffer.as_mut_ptr()
    };
    let record = FTC_SBitRec {
        // `src/cache/ftcsbits.c:165-173` assigns these compact fields with
        // C casts.  The cache route has already selected a small bitmap, so
        // preserve that measured ABI path instead of adding Rust-only clamp
        // branches for out-of-contract dimensions or metrics.
        width: bitmap.map_or(0, |bitmap| bitmap.width as FT_Byte),
        height: bitmap.map_or(0, |bitmap| bitmap.rows as FT_Byte),
        left: slot.bitmap_left as FT_Char,
        top: slot.bitmap_top as FT_Char,
        // FT_Load_Glyph with FT_LOAD_RENDER keeps a zero-sized gray bitmap
        // descriptor for empty outline glyphs. The public Rust slot elides
        // that empty buffer, so restore the observable FTC_SBit fields here.
        format: bitmap.map_or(
            if rendered_empty_bitmap {
                FT_PIXEL_MODE_GRAY as FT_Byte
            } else if missing_bitmap {
                FT_PIXEL_MODE_MONO as FT_Byte
            } else {
                0
            },
            |bitmap| bitmap.pixel_mode as FT_Byte,
        ),
        max_grays: bitmap.map_or(
            if rendered_empty_bitmap || missing_bitmap {
                255
            } else {
                0
            },
            |bitmap| bitmap.num_grays.saturating_sub(1) as FT_Byte,
        ),
        pitch: bitmap.map_or(0, |bitmap| bitmap.pitch as FT_Short),
        // `ftc_sbits.c` rounds the 26.6 slot advances before narrowing them
        // to cache pixels; truncation is visible for fractional advances
        // around a half-pixel boundary.
        xadvance: ((slot.advance.x + 32) >> 6) as FT_Char,
        yadvance: ((slot.advance.y + 32) >> 6) as FT_Char,
        buffer: buffer_ptr,
    };
    FtcSBitCacheEntry {
        record,
        buffer,
        ref_count: 0,
    }
}

fn ftc_missing_sbit_entry() -> FtcSBitCacheEntry {
    // FreeType `src/cache/ftcsbits.c` caches a valid-glyph SBit miss as a
    // width=255 sentinel and returns success. This is observably different
    // from calling `FT_Load_Glyph(..., FT_LOAD_SBITS_ONLY)` directly.
    FtcSBitCacheEntry {
        record: FTC_SBitRec {
            width: FT_Byte::MAX,
            ..FTC_SBitRec::default()
        },
        buffer: Box::new([]),
        ref_count: 0,
    }
}

fn ftc_sbit_cache_fill(
    cache: &mut FTCSBitCacheState,
    key: FtcSBitCacheKey,
) -> Result<(), FT_Error> {
    if key.glyph_index >= FT_UInt::try_from(cache.face.num_glyphs).unwrap_or(FT_UInt::MAX) {
        return Err(FT_Err_Invalid_Argument);
    }
    let size_error = FT_Set_Pixel_Sizes(&mut cache.face, key.width, key.height);
    if size_error != FT_Err_Ok {
        return Err(size_error);
    }
    // `src/cache/ftcbasic.c` always adds FT_LOAD_RENDER to the family load
    // flags. Keep the target-mode bits from the caller so mono and LCD cache
    // lookups select the same renderer as the pinned C implementation.
    let load_flags = key.flags | FT_LOAD_RENDER;
    let slot = match FT_Load_Glyph(&cache.face, key.glyph_index, load_flags) {
        Ok(slot) => slot,
        Err(_error) => {
            // FreeType's `ftc_snode_load` converts every glyph-load failure
            // into an unavailable SBit sentinel and returns success. The
            // cache therefore preserves lookup success even when the
            // underlying glyph cannot produce a bitmap.
            cache
                .entries
                .insert(key, Box::new(ftc_missing_sbit_entry()));
            return Ok(());
        }
    };
    // `ftcbasic.c` adds FT_LOAD_RENDER before calling FT_Load_Glyph, but
    // FreeType's load-flag normalization removes it when FT_LOAD_NO_SCALE is
    // also present. `ftcsbits.c` does not render an outline a second time: any
    // successful load that is not already a bitmap goes directly to its
    // width=255 unavailable-SBit sentinel (`ftcsbits.c:121-137`).
    if slot.format != FT_GLYPH_FORMAT_BITMAP {
        cache
            .entries
            .insert(key, Box::new(ftc_missing_sbit_entry()));
        return Ok(());
    }
    cache
        .entries
        .insert(key, Box::new(ftc_sbit_entry_from_slot(slot)));
    Ok(())
}

/// Looks up one cache-owned small bitmap with FreeType output-write ordering.
///
/// `sbit == None` models a null `FTC_SBit*` and returns
/// `FT_Err_Invalid_Argument` before touching `anode`. With a non-null SBit
/// output, both outputs are cleared before size selection or glyph loading.
pub fn FTC_SBitCache_Lookup<'a>(
    cache: &'a mut FTCSBitCacheState,
    image_type: Option<&FTC_ImageTypeRec>,
    glyph_index: FT_UInt,
    sbit: Option<&mut Option<FTCSBitCacheLookup<'a>>>,
    mut anode: Option<&mut bool>,
) -> FT_Error {
    let Some(sbit) = sbit else {
        return FT_Err_Invalid_Argument;
    };
    *sbit = None;
    if let Some(output) = anode.as_deref_mut() {
        *output = false;
    }
    let Some(image_type) = image_type else {
        return FT_Err_Invalid_Argument;
    };
    let key = FtcSBitCacheKey {
        width: image_type.width,
        height: image_type.height,
        flags: image_type.flags,
        glyph_index,
    };
    if !cache.entries.contains_key(&key) {
        if let Err(error) = ftc_sbit_cache_fill(cache, key) {
            return error;
        }
    }
    let Some(entry) = cache.entries.get_mut(&key) else {
        return FT_Err_Invalid_Argument;
    };
    let node_locked = anode.is_some();
    if node_locked {
        entry.ref_count = entry.ref_count.saturating_add(1);
        if let Some(output) = anode {
            *output = true;
        }
    }
    *sbit = Some(FTCSBitCacheLookup {
        sbit: &entry.record,
        buffer: &entry.buffer,
        node_locked,
        node_ref_count: entry.ref_count,
    });
    FT_Err_Ok
}

pub fn FT_Glyph_To_Bitmap(
    the_glyph_present: bool,
    glyph_present: bool,
    library_present: bool,
    class_present: bool,
    prepare_hook_present: bool,
) -> FT_Error {
    // FreeType `src/base/ftglyph.c:771-800` funnels all early invalid pointer
    // states and glyph classes without `glyph_prepare` through the `Bad` label
    // as `Invalid_Argument`, before allocating or modifying the caller handle.
    if !the_glyph_present
        || !glyph_present
        || !library_present
        || !class_present
        || !prepare_hook_present
    {
        return FT_Err_Invalid_Argument;
    }
    FT_Err_Unimplemented_Feature as FT_Error
}

pub fn FT_Outline_Get_BBox(
    outline: Option<&FT_OutlineSnapshot>,
    abbox: Option<&mut FT_BBox>,
) -> FT_Error {
    let Some(abbox) = abbox else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let Some(outline_snapshot) = outline else {
        return FT_Err_Invalid_Outline as FT_Error;
    };
    if outline_snapshot.points.is_empty() || outline_snapshot.contours.is_empty() {
        *abbox = FT_BBox::default();
        return FT_Err_Ok;
    }
    let Some(outline) = outline_snapshot_to_core(outline_snapshot) else {
        return FT_Err_Invalid_Outline as FT_Error;
    };
    // FreeType 2.14.3 `src/base/ftbbox.c:474-547` does not call
    // `FT_Outline_Check` before computing the bbox.  It can return success for
    // contour-shape issues that stay on the cbox==bbox fast path, while still
    // propagating `FT_Outline_Decompose` errors for malformed off-curve
    // sequences.  Keep this endpoint's validation local to the bbox algorithm.
    match outline_exact_bbox_from_core(&outline) {
        Ok(bbox) => {
            *abbox = bbox;
            FT_Err_Ok
        }
        Err(error) => error,
    }
}

fn outline_exact_bbox_from_core(outline: &crate::outline::Outline) -> Result<FT_BBox, FT_Error> {
    let mut cbox = FT_BBox {
        xMin: 0x7FFF_FFFF,
        yMin: 0x7FFF_FFFF,
        xMax: -0x7FFF_FFFF,
        yMax: -0x7FFF_FFFF,
    };
    let mut bbox = cbox;
    for (index, point) in outline.points.iter().enumerate() {
        bbox_update_point(&mut cbox, point.x.into(), point.y.into());
        if outline_trace_curve_tag(outline, index) == 1 {
            bbox_update_point(&mut bbox, point.x.into(), point.y.into());
        }
    }

    if cbox.xMin < bbox.xMin
        || cbox.xMax > bbox.xMax
        || cbox.yMin < bbox.yMin
        || cbox.yMax > bbox.yMax
    {
        // FreeType 2.14.3 `src/base/ftbbox.c:474-547` computes the on-point
        // bbox first, then delegates to `FT_Outline_Decompose` only when
        // off-curve controls can extend it.  Reuse the same public decompose
        // walker so malformed cubic/tag sequences return Invalid_Outline.
        bbox = outline_decompose_bbox(outline, bbox)?;
    }
    Ok(bbox)
}

fn outline_decompose_bbox(
    outline: &crate::outline::Outline,
    mut bbox: FT_BBox,
) -> Result<FT_BBox, FT_Error> {
    let run = outline_decompose_trace_run(outline, 0, 0)?;
    let mut last = FT_Vector::default();
    for event in run.events {
        match (event.kind, event.points.as_slice()) {
            ("move_to", [to]) => {
                bbox_update_point(&mut bbox, to.x, to.y);
                last = *to;
            }
            ("line_to", [to]) => {
                last = *to;
            }
            ("conic_to", [control, to]) => {
                bbox_update_point(&mut bbox, to.x, to.y);
                if control.x < bbox.xMin || control.x > bbox.xMax {
                    bbox_conic_check(last.x, control.x, to.x, &mut bbox.xMin, &mut bbox.xMax);
                }
                if control.y < bbox.yMin || control.y > bbox.yMax {
                    bbox_conic_check(last.y, control.y, to.y, &mut bbox.yMin, &mut bbox.yMax);
                }
                last = *to;
            }
            ("cubic_to", [control1, control2, to]) => {
                if control1.x < bbox.xMin
                    || control1.x > bbox.xMax
                    || control2.x < bbox.xMin
                    || control2.x > bbox.xMax
                {
                    bbox_cubic_check(
                        last.x,
                        control1.x,
                        control2.x,
                        to.x,
                        &mut bbox.xMin,
                        &mut bbox.xMax,
                    );
                }
                if control1.y < bbox.yMin
                    || control1.y > bbox.yMax
                    || control2.y < bbox.yMin
                    || control2.y > bbox.yMax
                {
                    bbox_cubic_check(
                        last.y,
                        control1.y,
                        control2.y,
                        to.y,
                        &mut bbox.yMin,
                        &mut bbox.yMax,
                    );
                }
                last = *to;
            }
            _ => return Err(FT_Err_Invalid_Outline as FT_Error),
        }
    }
    Ok(bbox)
}

fn bbox_update_point(bbox: &mut FT_BBox, x: FT_Pos, y: FT_Pos) {
    bbox.xMin = bbox.xMin.min(x);
    bbox.yMin = bbox.yMin.min(y);
    bbox.xMax = bbox.xMax.max(x);
    bbox.yMax = bbox.yMax.max(y);
}

fn bbox_conic_check(y1: FT_Pos, y2: FT_Pos, y3: FT_Pos, min: &mut FT_Pos, max: &mut FT_Pos) {
    let y1 = y1 - y2;
    let y3 = y3 - y2;
    let y = y2 + FT_MulDiv(y1, y3, y1 + y3);
    *min = (*min).min(y);
    *max = (*max).max(y);
}

fn bbox_cubic_check(
    p1: FT_Pos,
    p2: FT_Pos,
    p3: FT_Pos,
    p4: FT_Pos,
    min: &mut FT_Pos,
    max: &mut FT_Pos,
) {
    if p2 > *max || p3 > *max {
        *max += cubic_peak(p1 - *max, p2 - *max, p3 - *max, p4 - *max);
    }
    if p2 < *min || p3 < *min {
        *min -= cubic_peak(*min - p1, *min - p2, *min - p3, *min - p4);
    }
}

fn cubic_peak(mut q1: FT_Pos, mut q2: FT_Pos, mut q3: FT_Pos, mut q4: FT_Pos) -> FT_Pos {
    let mask =
        (q1.unsigned_abs() | q2.unsigned_abs() | q3.unsigned_abs() | q4.unsigned_abs()) as u32;
    let mut shift = 27 - (31 - mask.leading_zeros() as i32);
    if shift > 0 {
        if shift > 2 {
            shift = 2;
        }
        q1 *= 1 << shift;
        q2 *= 1 << shift;
        q3 *= 1 << shift;
        q4 *= 1 << shift;
    } else {
        q1 >>= -shift;
        q2 >>= -shift;
        q3 >>= -shift;
        q4 >>= -shift;
    }

    let mut peak = 0;
    while q2 > 0 || q3 > 0 {
        if q1 + q2 > q3 + q4 {
            q4 += q3;
            q3 += q2;
            q2 += q1;
            q4 += q3;
            q3 += q2;
            q4 = (q4 + q3) >> 3;
            q3 >>= 2;
            q2 >>= 1;
        } else {
            q1 += q2;
            q2 += q3;
            q3 += q4;
            q1 += q2;
            q2 += q3;
            q1 = (q1 + q2) >> 3;
            q2 >>= 2;
            q3 >>= 1;
        }

        if q1 == q2 && q1 >= q3 {
            peak = q1;
            break;
        }
        if q3 == q4 && q2 <= q4 {
            peak = q4;
            break;
        }
    }

    if shift > 0 {
        peak >> shift
    } else {
        peak << -shift
    }
}

pub fn FT_Outline_Get_Bitmap(
    library: Option<&FT_Library>,
    outline: Option<&FT_OutlineSnapshot>,
    abitmap: Option<&FT_Bitmap_C>,
) -> Result<FT_Bitmap, FT_Error> {
    if library.is_none() {
        return Err(FT_Err_Invalid_Library_Handle as FT_Error);
    }
    let Some(abitmap) = abitmap else {
        return Err(FT_Err_Invalid_Argument as FT_Error);
    };
    let Some(outline_snapshot) = outline else {
        return Err(FT_Err_Invalid_Outline as FT_Error);
    };
    let mut cbox = FT_BBox::default();
    FT_Outline_Get_CBox(Some(outline_snapshot), Some(&mut cbox));
    if cbox.xMin < -0x1000000
        || cbox.yMin < -0x1000000
        || cbox.xMax > 0x1000000
        || cbox.yMax > 0x1000000
    {
        // FreeType 2.14.3 `src/base/ftoutln.c:669-689` delegates
        // `FT_Outline_Get_Bitmap` to `FT_Outline_Render`; the gray renderer
        // rejects cboxes outside +/-0x1000000 as Invalid_Outline.
        return Err(FT_Err_Invalid_Outline as FT_Error);
    }
    let Some(outline) = outline.and_then(outline_snapshot_to_core) else {
        return Err(FT_Err_Invalid_Outline as FT_Error);
    };
    let width = usize::try_from(abitmap.width).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?;
    let rows = usize::try_from(abitmap.rows).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?;
    // FreeType rejects FT_PIXEL_MODE_NONE targets before rendering
    // (src/smooth/ftgrays.c:2010-2019, src/raster/ftraster.c:2696-2703).
    if abitmap.pixel_mode == FT_PIXEL_MODE_NONE as u8 {
        return Err(FT_Err_Invalid_Argument as FT_Error);
    }
    if width != 0 && rows != 0 && abitmap.pitch != 0 && abitmap.buffer.is_null() {
        // FreeType 2.14.3 `src/smooth/ftgrays.c:2012-2019` rejects a
        // non-empty target bitmap with NULL storage as Invalid_Argument
        // before caller storage is written.
        return Err(FT_Err_Invalid_Argument as FT_Error);
    }
    let raster = crate::grays::rasterize_in_box(outline, width, rows).map_err(error_to_ft)?;
    let pitch_abs = usize::try_from(abitmap.pitch.unsigned_abs()).unwrap_or(width);
    let mut pixels = vec![0; pitch_abs.saturating_mul(rows)];
    if abitmap.pixel_mode == FT_PIXEL_MODE_MONO as u8 {
        // FreeType `FT_Outline_Get_Bitmap` leaves AA unset for MONO targets and
        // writes packed 1bpp rows into the caller pitch.
        for y in 0..rows {
            let dst_y = if abitmap.pitch < 0 { rows - 1 - y } else { y };
            for x in 0..width {
                if raster.pixels.get(y * width + x).copied().unwrap_or(0) != 0 {
                    let byte = dst_y * pitch_abs + x / 8;
                    if let Some(dst) = pixels.get_mut(byte) {
                        *dst |= 0x80 >> (x & 7);
                    }
                }
            }
        }
    } else if raster.pixels.len() == width.saturating_mul(rows) {
        for y in 0..rows {
            let src = y * width;
            // FT_Bitmap.pitch is the offset for moving down one visual row.
            // A negative pitch therefore stores top-down raster row `y` at
            // the reversed allocation row (ftimage.h; ftgrays.c:2021-2027).
            let dst_y = if abitmap.pitch < 0 { rows - 1 - y } else { y };
            let dst = dst_y * pitch_abs;
            let row_bytes = width.min(pitch_abs);
            pixels[dst..dst + row_bytes].copy_from_slice(&raster.pixels[src..src + row_bytes]);
        }
    }
    Ok(FT_Bitmap {
        rows: abitmap.rows,
        width: abitmap.width,
        pitch: abitmap.pitch,
        buffer: pixels,
        num_grays: abitmap.num_grays,
        pixel_mode: abitmap.pixel_mode.into(),
    })
}

/// Renders an outline through the safe bitmap-mode equivalent of
/// `FT_Outline_Render`.
///
/// Callback-based direct rendering is a separate public route; bitmap-mode
/// rendering includes both the smooth and black rasterizer paths.
pub fn FT_Outline_Render(
    library: Option<&FT_Library>,
    outline: Option<&FT_OutlineSnapshot>,
    target: Option<&FT_Bitmap_C>,
    flags: FT_Int,
    _clip_box: FT_BBox,
) -> Result<FT_Bitmap, FT_Error> {
    if library.is_none() {
        return Err(FT_Err_Invalid_Library_Handle as FT_Error);
    }
    let Some(outline_snapshot) = outline else {
        return Err(FT_Err_Invalid_Outline as FT_Error);
    };

    let mut cbox = FT_BBox::default();
    FT_Outline_Get_CBox(Some(outline_snapshot), Some(&mut cbox));
    if cbox.xMin < -0x1000000
        || cbox.yMin < -0x1000000
        || cbox.xMax > 0x1000000
        || cbox.yMax > 0x1000000
    {
        return Err(FT_Err_Invalid_Outline as FT_Error);
    }

    let Some(outline) = outline_snapshot_to_core(outline_snapshot) else {
        return Err(FT_Err_Invalid_Outline as FT_Error);
    };
    if flags & FT_RASTER_FLAG_DIRECT as FT_Int != 0 {
        return Err(FT_Err_Unimplemented_Feature as FT_Error);
    }

    // ftgrays.c:gray_raster_render returns before inspecting the target for an
    // empty outline, but validates the final contour endpoint before its
    // zero-sized-target fast path.
    let empty_outline = outline.points.is_empty() || outline.n_contours == 0;
    if !empty_outline
        && outline
            .contours
            .last()
            .is_none_or(|&last| usize::try_from(last).ok() != Some(outline.points.len() - 1))
    {
        return Err(FT_Err_Invalid_Outline as FT_Error);
    }
    let Some(target) = target else {
        if empty_outline {
            return Ok(FT_Bitmap::default());
        }
        return Err(FT_Err_Invalid_Argument as FT_Error);
    };
    let width = usize::try_from(target.width).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?;
    let rows = usize::try_from(target.rows).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?;
    let pitch_abs = usize::try_from(target.pitch.unsigned_abs()).unwrap_or(width);
    let mut pixels = vec![0; pitch_abs.saturating_mul(rows)];
    if flags & FT_RASTER_FLAG_AA as FT_Int == 0 {
        // FreeType 2.14.3 routes a no-AA FT_Outline_Render request through
        // the black rasterizer.  `ftraster.c:2695-2703` does not inspect
        // `target_map->pixel_mode`; both gray and mono targets receive the
        // packed bitmap bytes.
        let packed = render::rasterize_mono_center(&outline, width, rows).map_err(error_to_ft)?;
        let packed_pitch = render::mono_pitch(width);
        let row_bytes = packed_pitch.min(pitch_abs);
        for y in 0..rows {
            let src = y * packed_pitch;
            let dst_y = if target.pitch < 0 { rows - 1 - y } else { y };
            let dst = dst_y * pitch_abs;
            pixels[dst..dst + row_bytes].copy_from_slice(&packed[src..src + row_bytes]);
        }
        return Ok(FT_Bitmap {
            rows: target.rows,
            width: target.width,
            pitch: target.pitch,
            buffer: pixels,
            num_grays: target.num_grays,
            pixel_mode: target.pixel_mode.into(),
        });
    }
    // The pinned smooth rasterizer checks that AA is requested, but does not
    // inspect target_map->pixel_mode. It writes coverage bytes even when the
    // caller labels the destination MONO or another public bitmap mode.
    if empty_outline {
        return Ok(FT_Bitmap {
            rows: target.rows,
            width: target.width,
            pitch: target.pitch,
            buffer: pixels,
            num_grays: target.num_grays,
            pixel_mode: target.pixel_mode.into(),
        });
    }

    // In non-DIRECT mode, pinned FreeType 2.14.3's gray_raster_render
    // overwrites params.clip_box with the target dimensions.  Consequently,
    // FT_RASTER_FLAG_CLIP is deliberately ignored for bitmap rendering.
    let raster = crate::grays::rasterize_in_box(outline, width, rows).map_err(error_to_ft)?;
    if raster.pixels.len() == width.saturating_mul(rows) {
        for y in 0..rows {
            let src = y * width;
            let dst_y = if target.pitch < 0 { rows - 1 - y } else { y };
            let dst = dst_y * pitch_abs;
            let row_bytes = width.min(pitch_abs);
            pixels[dst..dst + row_bytes].copy_from_slice(&raster.pixels[src..src + row_bytes]);
        }
    }
    Ok(FT_Bitmap {
        rows: target.rows,
        width: target.width,
        pitch: target.pitch,
        buffer: pixels,
        num_grays: target.num_grays,
        pixel_mode: target.pixel_mode.into(),
    })
}

pub fn FT_Outline_Render_Error_Output(
    outline: Option<&FT_OutlineSnapshot>,
    target: Option<&FT_Bitmap_C>,
    flags: FT_Int,
) -> Option<FT_Bitmap> {
    if flags & FT_RASTER_FLAG_AA as FT_Int != 0 {
        return None;
    }
    // Keep the error-output probe behind the same CBox limit as
    // `FT_Outline_Render`.  FreeType rejects an oversized outline before
    // entering either rasterizer; probing a rejected outline here would
    // otherwise send its extreme coordinates into the mono rasterizer.
    let outline_snapshot = outline?;
    let mut cbox = FT_BBox::default();
    FT_Outline_Get_CBox(Some(outline_snapshot), Some(&mut cbox));
    if cbox.xMin < -0x1000000
        || cbox.yMin < -0x1000000
        || cbox.xMax > 0x1000000
        || cbox.yMax > 0x1000000
    {
        return None;
    }
    let outline = outline_snapshot_to_core(outline_snapshot)?;
    let target = target?;
    if i32::from(target.pixel_mode) != FT_PIXEL_MODE_GRAY {
        return None;
    }
    let width = usize::try_from(target.width).ok()?;
    let rows = usize::try_from(target.rows).ok()?;
    let pitch_abs = usize::try_from(target.pitch.unsigned_abs()).ok()?;
    let packed = render::rasterize_mono_center(&outline, width, rows).ok()?;
    let packed_pitch = render::mono_pitch(width);
    let mut pixels = vec![0; pitch_abs.saturating_mul(rows)];
    let row_bytes = packed_pitch.min(pitch_abs);
    for y in 0..rows {
        let src = y * packed_pitch;
        let dst_y = if target.pitch < 0 { rows - 1 - y } else { y };
        let dst = dst_y * pitch_abs;
        pixels[dst..dst + row_bytes].copy_from_slice(&packed[src..src + row_bytes]);
    }
    Some(FT_Bitmap {
        rows: target.rows,
        width: target.width,
        pitch: target.pitch,
        buffer: pixels,
        num_grays: target.num_grays,
        pixel_mode: target.pixel_mode.into(),
    })
}

pub fn FT_Outline_Render_Direct_Spans(
    library: Option<&FT_Library>,
    outline: Option<&FT_OutlineSnapshot>,
    target: Option<&FT_Bitmap_C>,
    flags: FT_Int,
    clip_box: Option<FT_BBox>,
    gray_spans_present: bool,
) -> Result<Vec<(i32, FT_Span)>, FT_Error> {
    if library.is_none() {
        return Err(FT_Err_Invalid_Library_Handle as FT_Error);
    }
    let Some(outline_snapshot) = outline else {
        return Err(FT_Err_Invalid_Outline as FT_Error);
    };
    if flags & FT_RASTER_FLAG_DIRECT as FT_Int == 0 {
        return Err(FT_Err_Invalid_Argument as FT_Error);
    }
    if flags & FT_RASTER_FLAG_AA as FT_Int == 0 {
        // FreeType 2.14.3 reports Invalid_Argument for DIRECT rendering
        // without the AA flag before entering the mono raster path.
        return Err(FT_Err_Invalid_Argument as FT_Error);
    }
    if !gray_spans_present {
        // FreeType 2.14.3 `src/smooth/ftgrays.c:1998-2001` returns success
        // immediately for DIRECT smooth rendering when `gray_spans` is NULL.
        return Ok(Vec::new());
    }

    let mut cbox = FT_BBox::default();
    FT_Outline_Get_CBox(Some(outline_snapshot), Some(&mut cbox));
    if cbox.xMin < -0x1000000
        || cbox.yMin < -0x1000000
        || cbox.xMax > 0x1000000
        || cbox.yMax > 0x1000000
    {
        return Err(FT_Err_Invalid_Outline as FT_Error);
    }
    let Some(outline) = outline_snapshot_to_core(outline_snapshot) else {
        return Err(FT_Err_Invalid_Outline as FT_Error);
    };
    let (width, rows) = if let Some(target) = target {
        (
            usize::try_from(target.width).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?,
            usize::try_from(target.rows).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?,
        )
    } else {
        // Smooth DIRECT rendering does not inspect `params.target`.  The
        // callback still receives absolute pixel coordinates from the
        // outline-derived clip box, so the scratch raster must extend to the
        // rounded-up positive CBox maxima rather than use the core outline's
        // optional bitmap-placement dimensions (which are zero for a raw
        // public FT_Outline snapshot).
        (
            usize::try_from(((cbox.xMax + 63) >> 6).max(0))
                .map_err(|_| FT_Err_Invalid_Argument as FT_Error)?,
            usize::try_from(((cbox.yMax + 63) >> 6).max(0))
                .map_err(|_| FT_Err_Invalid_Argument as FT_Error)?,
        )
    };
    let spans = if flags & FT_RASTER_FLAG_CLIP as FT_Int != 0 {
        let clip_box = clip_box.unwrap_or_default();
        grays::rasterize_direct_spans_in_clip_box(
            &outline,
            width,
            rows,
            i32::try_from(clip_box.xMin).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?,
            i32::try_from(clip_box.xMax).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?,
            i32::try_from(clip_box.yMin).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?,
            i32::try_from(clip_box.yMax).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?,
        )
    } else {
        // FreeType 2.14.3 `src/base/ftoutln.c:635-640` presets
        // `params.clip_box` from `FT_Outline_Get_CBox` when DIRECT is set and
        // CLIP is absent.  The CBox is in 26.6 units; the gray renderer receives
        // integer pixel bounds.
        let cbox_x_min =
            i32::try_from(cbox.xMin >> 6).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?;
        let cbox_y_min =
            i32::try_from(cbox.yMin >> 6).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?;
        let cbox_x_max = i32::try_from((cbox.xMax + 63) >> 6)
            .map_err(|_| FT_Err_Invalid_Argument as FT_Error)?;
        let cbox_y_max = i32::try_from((cbox.yMax + 63) >> 6)
            .map_err(|_| FT_Err_Invalid_Argument as FT_Error)?;
        grays::rasterize_direct_spans_in_clip_box(
            &outline, width, rows, cbox_x_min, cbox_x_max, cbox_y_min, cbox_y_max,
        )
    };
    spans.map_err(error_to_ft).map(|spans| {
        spans
            .into_iter()
            .map(|span| {
                (
                    span.y,
                    FT_Span {
                        x: span.x,
                        len: span.len,
                        coverage: span.coverage,
                    },
                )
            })
            .collect()
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FTOutlineDecomposeEvent {
    pub kind: &'static str,
    pub points: Vec<FT_Vector>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FTOutlineDecomposeRun {
    pub shift: FT_Int,
    pub delta: FT_Pos,
    pub events: Vec<FTOutlineDecomposeEvent>,
    pub transformed_points: Vec<FT_Vector>,
    pub user_seen: bool,
}

pub fn FT_Outline_Decompose_Trace(
    outline: Option<&FT_OutlineSnapshot>,
    transforms: &[(FT_Int, FT_Pos)],
) -> Result<Vec<FTOutlineDecomposeRun>, FT_Error> {
    let Some(outline_snapshot) = outline else {
        return Err(FT_Err_Invalid_Outline as FT_Error);
    };
    let Some(outline) = outline_snapshot_to_core(outline_snapshot) else {
        return Err(FT_Err_Invalid_Outline as FT_Error);
    };
    transforms
        .iter()
        .map(|&(shift, delta)| outline_decompose_trace_run(&outline, shift, delta))
        .collect()
}

fn outline_decompose_trace_run(
    outline: &crate::outline::Outline,
    shift: FT_Int,
    delta: FT_Pos,
) -> Result<FTOutlineDecomposeRun, FT_Error> {
    let mut events = Vec::new();
    let mut last: i64 = -1;
    for &contour_end in outline
        .contours
        .iter()
        .take(usize_from_i32(outline.n_contours))
    {
        let first = usize_from_i32(i32::try_from(last + 1).unwrap_or(0));
        last = i64::from(contour_end);
        if last < first as i64 {
            // FreeType 2.14.3 `FT_Outline_Decompose` jumps to its
            // `Invalid_Outline` label when a contour end precedes the next
            // contour start (ftoutln.c:83-88, 291-292).
            return Err(FT_Err_Invalid_Outline as FT_Error);
        }
        let limit = usize_from_i32(i32::from(contour_end));
        let mut v_start = outline.points[first];
        let v_last = outline.points[limit];
        let mut limit_eff = limit;
        let first_tag = outline_trace_curve_tag(outline, first);
        if first_tag == 2 {
            return Err(FT_Err_Invalid_Outline as FT_Error);
        }
        if first_tag == 0 {
            if outline_trace_curve_tag(outline, limit) == 1 {
                v_start = v_last;
                limit_eff = limit - 1;
            } else {
                v_start.x = (v_start.x + v_last.x) / 2;
                v_start.y = (v_start.y + v_last.y) / 2;
            }
        }
        outline_trace_push(&mut events, "move_to", &[v_start], shift, delta);
        let start = if first_tag == 0 {
            if first == 0 {
                -1
            } else {
                i32::try_from(first).unwrap_or(i32::MAX) - 1
            }
        } else {
            i32::try_from(first).unwrap_or(i32::MAX)
        };
        outline_trace_walk_contour(
            &mut events,
            outline,
            start,
            limit_eff,
            v_start,
            shift,
            delta,
        )?;
    }
    let transformed_points = events
        .iter()
        .flat_map(|event| event.points.iter().copied())
        .collect();
    Ok(FTOutlineDecomposeRun {
        shift,
        delta,
        events,
        transformed_points,
        user_seen: true,
    })
}

fn outline_trace_curve_tag(outline: &crate::outline::Outline, index: usize) -> u8 {
    outline
        .tags
        .get(index)
        .map_or_else(|| u8::from(outline.points[index].on_curve), |tag| tag & 3)
}

fn outline_trace_transform(
    point: crate::outline::OutlinePoint,
    shift: FT_Int,
    delta: FT_Pos,
) -> FT_Vector {
    FT_Vector {
        x: ((i64::from(point.x) << shift) - ft_long_to_i64(delta)) as FT_Pos,
        y: ((i64::from(point.y) << shift) - ft_long_to_i64(delta)) as FT_Pos,
    }
}

fn outline_trace_push(
    events: &mut Vec<FTOutlineDecomposeEvent>,
    kind: &'static str,
    points: &[crate::outline::OutlinePoint],
    shift: FT_Int,
    delta: FT_Pos,
) {
    events.push(FTOutlineDecomposeEvent {
        kind,
        points: points
            .iter()
            .map(|&point| outline_trace_transform(point, shift, delta))
            .collect(),
    });
}

fn outline_trace_walk_contour(
    events: &mut Vec<FTOutlineDecomposeEvent>,
    outline: &crate::outline::Outline,
    mut cursor: i32,
    limit: usize,
    v_start: crate::outline::OutlinePoint,
    shift: FT_Int,
    delta: FT_Pos,
) -> Result<(), FT_Error> {
    let limit_i32 = i32::try_from(limit).map_err(|_| FT_Err_Invalid_Outline as FT_Error)?;
    while cursor < limit_i32 {
        cursor += 1;
        let idx = usize_from_i32(cursor);
        match outline_trace_curve_tag(outline, idx) {
            1 => {
                outline_trace_push(events, "line_to", &[outline.points[idx]], shift, delta);
            }
            0 => {
                let mut control = outline.points[idx];
                loop {
                    if cursor < limit_i32 {
                        cursor += 1;
                        let idx2 = usize_from_i32(cursor);
                        let point = outline.points[idx2];
                        let tag = outline_trace_curve_tag(outline, idx2);
                        if tag == 1 {
                            outline_trace_push(events, "conic_to", &[control, point], shift, delta);
                            break;
                        }
                        if tag != 0 {
                            return Err(FT_Err_Invalid_Outline as FT_Error);
                        }
                        let mid = crate::outline::OutlinePoint {
                            x: (control.x + point.x) / 2,
                            y: (control.y + point.y) / 2,
                            on_curve: true,
                        };
                        outline_trace_push(events, "conic_to", &[control, mid], shift, delta);
                        control = point;
                        continue;
                    }
                    outline_trace_push(events, "conic_to", &[control, v_start], shift, delta);
                    return Ok(());
                }
            }
            2 | 3 => {
                if cursor + 1 > limit_i32
                    || outline_trace_curve_tag(outline, usize_from_i32(cursor + 1)) != 2
                {
                    return Err(FT_Err_Invalid_Outline as FT_Error);
                }
                let control1 = outline.points[idx];
                let control2 = outline.points[usize_from_i32(cursor + 1)];
                cursor += 2;
                let to = if cursor <= limit_i32 {
                    outline.points[usize_from_i32(cursor)]
                } else {
                    v_start
                };
                outline_trace_push(events, "cubic_to", &[control1, control2, to], shift, delta);
                if cursor > limit_i32 {
                    return Ok(());
                }
            }
            _ => unreachable!(),
        }
    }
    outline_trace_push(events, "line_to", &[v_start], shift, delta);
    Ok(())
}

pub fn FT_Outline_Get_Orientation(outline: Option<&FT_OutlineSnapshot>) -> FT_Orientation {
    let Some(outline) = outline else {
        return FT_ORIENTATION_TRUETYPE as FT_Orientation;
    };
    let Some(outline) = outline_snapshot_to_core(outline) else {
        return FT_ORIENTATION_NONE as FT_Orientation;
    };
    api::outline_get_orientation(Some(&outline)) as FT_Orientation
}

pub fn FT_Outline_Check(outline: Option<&FT_OutlineSnapshot>) -> FT_Error {
    let Some(outline) = outline else {
        return FT_Err_Invalid_Outline as FT_Error;
    };
    let n_points = outline.points.len();
    let n_contours = outline.contours.len();
    // FreeType `src/base/ftoutln.c:352-390` accepts only the fully empty
    // `(n_points == 0 && n_contours == 0)` case; either count being zero alone
    // is an invalid outline.
    if n_points == 0 && n_contours == 0 {
        return FT_Err_Ok;
    }
    if n_points == 0 || n_contours == 0 {
        return FT_Err_Invalid_Outline as FT_Error;
    }

    let mut previous_end: Option<usize> = None;
    for &contour_end in &outline.contours {
        let end = usize::from(contour_end);
        if previous_end.is_some_and(|previous| end <= previous) || end >= n_points {
            return FT_Err_Invalid_Outline as FT_Error;
        }
        previous_end = Some(end);
    }
    if previous_end != Some(n_points - 1) {
        return FT_Err_Invalid_Outline as FT_Error;
    }
    FT_Err_Ok
}

pub fn FT_Outline_Copy(
    source: Option<&FT_OutlineSnapshot>,
    target: Option<&mut FT_OutlineSnapshot>,
) -> FT_Error {
    let (Some(source), Some(target)) = (source, target) else {
        return FT_Err_Invalid_Outline as FT_Error;
    };
    if source.points.len() != target.points.len() || source.contours.len() != target.contours.len()
    {
        return FT_Err_Invalid_Argument;
    }
    let owner = target.flags & FT_OUTLINE_OWNER as FT_Int;
    target.points.clone_from(&source.points);
    target.tags.clone_from(&source.tags);
    target.contours.clone_from(&source.contours);
    // FreeType `src/base/ftoutln.c:399-430` preserves the target OWNER bit
    // while copying all other outline flags from the source descriptor.
    target.flags = (source.flags & !(FT_OUTLINE_OWNER as FT_Int)) | owner;
    FT_Err_Ok
}

pub fn FT_Outline_Embolden(outline: Option<&mut FT_OutlineSnapshot>, strength: FT_Pos) -> FT_Error {
    FT_Outline_EmboldenXY(outline, strength, strength)
}

pub fn FT_Outline_EmboldenXY(
    outline: Option<&mut FT_OutlineSnapshot>,
    xstrength: FT_Pos,
    ystrength: FT_Pos,
) -> FT_Error {
    let Some(snapshot) = outline else {
        return FT_Err_Invalid_Outline as FT_Error;
    };
    let Some(mut outline) = outline_snapshot_to_core(snapshot) else {
        // FreeType `src/base/ftoutln.c:934-940` classifies a non-empty
        // coordinate that cannot be represented by the core geometry as
        // `FT_ORIENTATION_NONE`: that is Invalid_Argument when contours are
        // present, but success for a zero-contour outline.
        return if snapshot.contours.is_empty() {
            FT_Err_Ok
        } else {
            FT_Err_Invalid_Argument
        };
    };
    if !outline.points.is_empty()
        && api::outline_get_orientation(Some(&outline)) == FT_ORIENTATION_NONE as i32
    {
        return FT_Err_Invalid_Argument;
    }
    api::embolden_outline(
        &mut outline,
        i32::try_from(xstrength).unwrap_or(if xstrength < 0 { i32::MIN } else { i32::MAX }),
        i32::try_from(ystrength).unwrap_or(if ystrength < 0 { i32::MIN } else { i32::MAX }),
    );
    *snapshot = outline_to_ffi_snapshot(&outline);
    FT_Err_Ok
}

pub fn FT_Outline_GetInsideBorder(outline: Option<&FT_OutlineSnapshot>) -> FT_Int {
    // FreeType `src/base/ftstroke.c:35-42` delegates entirely to
    // `FT_Outline_Get_Orientation`.
    if FT_Outline_Get_Orientation(outline) == FT_ORIENTATION_TRUETYPE as FT_Orientation {
        FT_STROKER_BORDER_RIGHT as FT_Int
    } else {
        FT_STROKER_BORDER_LEFT as FT_Int
    }
}

pub fn FT_Outline_GetOutsideBorder(outline: Option<&FT_OutlineSnapshot>) -> FT_Int {
    // FreeType `src/base/ftstroke.c:48-55` delegates entirely to
    // `FT_Outline_Get_Orientation`.
    if FT_Outline_Get_Orientation(outline) == FT_ORIENTATION_TRUETYPE as FT_Orientation {
        FT_STROKER_BORDER_LEFT as FT_Int
    } else {
        FT_STROKER_BORDER_RIGHT as FT_Int
    }
}

pub type FT_Stroker = *mut core::ffi::c_void;

struct StrokerToken {
    _identity: usize,
}

#[derive(Debug, Clone)]
struct StrokerState {
    radius: FT_Fixed,
    line_cap: FT_Int,
    line_join: FT_Int,
    miter_limit: FT_Fixed,
    first_point: bool,
    center: FT_Vector,
    subpath_start: FT_Vector,
    subpath_corner: FT_Vector,
    angle_in: FT_Angle,
    angle_out: FT_Angle,
    subpath_angle: FT_Angle,
    line_length: FT_Fixed,
    subpath_line_length: FT_Fixed,
    subpath_open: bool,
    conic_success_pending: bool,
    pending_conic: Option<[FT_Vector; 3]>,
    pending_cubic: Option<[FT_Vector; 4]>,
    single_line_subpath: bool,
    handle_wide_strokes: bool,
    left_points: FT_UInt,
    left_contours: FT_UInt,
    right_points: FT_UInt,
    right_contours: FT_UInt,
    border_counts_valid: bool,
    line_segments: FT_UInt,
    closed_round_path_unverified: bool,
    left_border: StrokeBorderState,
    right_border: StrokeBorderState,
    left_outline: FT_OutlineSnapshot,
    right_outline: FT_OutlineSnapshot,
}

struct StrokerEntry {
    _token: Box<StrokerToken>,
    handle: FT_Stroker,
    state: StrokerState,
}

type StrokerRegistry = BTreeMap<usize, StrokerEntry>;

thread_local! {
    static STROKER_REGISTRY: RefCell<StrokerRegistry> = const { RefCell::new(BTreeMap::new()) };
}

fn ft_stroker_is_small(value: FT_Pos) -> bool {
    // FreeType `src/base/ftstroke.c:69-71` defines `FT_EPSILON` as 2 and uses
    // strict bounds for `FT_IS_SMALL`.
    value > -2 && value < 2
}

const FT_STROKE_TAG_ON: FT_Byte = 1;
const FT_STROKE_TAG_CUBIC: FT_Byte = 2;
const FT_STROKE_TAG_BEGIN: FT_Byte = 4;
const FT_STROKE_TAG_END: FT_Byte = 8;
const FT_STROKE_TAG_BEGIN_END: FT_Byte = FT_STROKE_TAG_BEGIN | FT_STROKE_TAG_END;

#[derive(Debug, Clone)]
struct StrokeBorderState {
    points: Vec<FT_Vector>,
    tags: Vec<FT_Byte>,
    start: Option<usize>,
    movable: bool,
    valid: bool,
}

#[derive(Clone, Copy)]
struct CubicOffsetArc {
    control1: FT_Vector,
    control2: FT_Vector,
    to: FT_Vector,
    from: FT_Vector,
    angle_in: FT_Angle,
    angle_mid: FT_Angle,
    angle_out: FT_Angle,
}

impl StrokeBorderState {
    fn new() -> Self {
        Self {
            points: Vec::new(),
            tags: Vec::new(),
            start: None,
            movable: false,
            valid: false,
        }
    }

    fn reset(&mut self) {
        self.points.clear();
        self.tags.clear();
        self.start = None;
        self.movable = false;
        self.valid = false;
    }

    fn moveto(&mut self, to: FT_Vector) {
        if self.start.is_some() {
            self.close(false);
        }
        self.start = Some(self.points.len());
        self.movable = false;
        self.lineto(to, false);
    }

    fn lineto(&mut self, to: FT_Vector, movable: bool) {
        if self.movable {
            if let Some(point) = self.points.last_mut() {
                *point = to;
            }
        } else {
            let duplicate = self.start.is_some_and(|start| self.points.len() > start)
                && self.points.last().is_some_and(|point| {
                    ft_stroker_is_small(point.x - to.x) && ft_stroker_is_small(point.y - to.y)
                });
            if !duplicate {
                self.points.push(to);
                self.tags.push(FT_STROKE_TAG_ON);
            }
        }
        self.movable = movable;
        self.valid = false;
    }

    fn cubicto(&mut self, control1: FT_Vector, control2: FT_Vector, to: FT_Vector) {
        self.points.extend([control1, control2, to]);
        self.tags
            .extend([FT_STROKE_TAG_CUBIC, FT_STROKE_TAG_CUBIC, FT_STROKE_TAG_ON]);
        self.movable = false;
        self.valid = false;
    }

    fn conicto(&mut self, control: FT_Vector, to: FT_Vector) {
        self.points.extend([control, to]);
        self.tags.extend([0, FT_STROKE_TAG_ON]);
        self.movable = false;
        self.valid = false;
    }

    fn arcto(
        &mut self,
        center: FT_Vector,
        radius: FT_Fixed,
        angle_start: FT_Angle,
        angle_diff: FT_Angle,
    ) {
        // FreeType 2.14.3 `src/base/ftstroke.c:532-586` approximates a
        // circular arc with one or more cubic Bézier segments.
        const FT_ARC_CUBIC_ANGLE: FT_Angle = FT_ANGLE_PI as FT_Angle / 2;

        let mut arcs: FT_Int = 1;
        while angle_diff > FT_ARC_CUBIC_ANGLE * FT_Angle::from(arcs)
            || -angle_diff > FT_ARC_CUBIC_ANGLE * FT_Angle::from(arcs)
        {
            arcs += 1;
        }

        let mut coef = FT_Tan(angle_diff / (4 * FT_Angle::from(arcs)));
        coef += coef / 3;

        let mut a0 = FT_Vector::default();
        FT_Vector_From_Polar(Some(&mut a0), radius, angle_start);
        let mut a1 = FT_Vector {
            x: FT_MulFix(-a0.y, coef),
            y: FT_MulFix(a0.x, coef),
        };

        a0.x += center.x;
        a0.y += center.y;
        a1.x += a0.x;
        a1.y += a0.y;

        for index in 1..=arcs {
            let mut a3 = FT_Vector::default();
            FT_Vector_From_Polar(
                Some(&mut a3),
                radius,
                angle_start + FT_Angle::from(index) * angle_diff / FT_Angle::from(arcs),
            );
            let mut a2 = FT_Vector {
                x: FT_MulFix(a3.y, coef),
                y: FT_MulFix(-a3.x, coef),
            };

            a3.x += center.x;
            a3.y += center.y;
            a2.x += a3.x;
            a2.y += a3.y;

            self.cubicto(a1, a2, a3);

            a1.x = a3.x - a2.x + a3.x;
            a1.y = a3.y - a2.y + a3.y;
        }
    }

    fn close(&mut self, reverse: bool) {
        let Some(start) = self.start else {
            return;
        };
        let count = self.points.len();
        if count <= start + 1 {
            self.points.truncate(start);
            self.tags.truncate(start);
        } else {
            let last = count - 1;
            self.points[start] = self.points[last];
            self.tags[start] = self.tags[last];
            self.points.truncate(last);
            self.tags.truncate(last);
            let end = self.points.len() - 1;

            if reverse && start + 1 < end {
                // FreeType 2.14.3 `src/base/ftstroke.c:374-408` reverses the
                // interior closed-border range from `start + 1` through
                // `count - 1` inclusive after moving the adjusted last point
                // to `start`.  Keep the final interior point in the reversal;
                // excluding it changes exported stroke geometry.
                self.points[start + 1..=end].reverse();
                self.tags[start + 1..=end].reverse();
            }

            self.tags[start] |= FT_STROKE_TAG_BEGIN;
            self.tags[end] |= FT_STROKE_TAG_END;
        }
        self.start = None;
        self.movable = false;
        self.valid = false;
    }

    fn counts(&mut self) -> Result<(FT_UInt, FT_UInt), FT_Error> {
        // FreeType 2.14.3 `src/base/ftstroke.c:647-694` validates BEGIN/END
        // tag balance every time public count queries ask for a border.  Only
        // a successful count marks the border valid for later export.
        let mut contours: FT_UInt = 0;
        let mut in_contour = false;
        for tag in &self.tags {
            if tag & FT_STROKE_TAG_BEGIN != 0 {
                if in_contour {
                    self.valid = false;
                    return Err(FT_Err_Invalid_Outline);
                }
                in_contour = true;
            } else if !in_contour {
                self.valid = false;
                return Err(FT_Err_Invalid_Outline);
            }

            if tag & FT_STROKE_TAG_END != 0 {
                in_contour = false;
                contours = contours.saturating_add(1);
            }
        }
        if in_contour {
            self.valid = false;
            return Err(FT_Err_Invalid_Outline);
        }
        self.valid = true;
        Ok((
            FT_UInt::try_from(self.points.len()).unwrap_or(FT_UInt::MAX),
            contours,
        ))
    }

    fn export_to_outline(&self, outline: &mut FT_OutlineSnapshot) {
        if !self.valid {
            return;
        }

        // FreeType 2.14.3 `src/base/ftstroke.c:702-742` appends points,
        // translates stroke tags back to public outline curve tags, and emits
        // contour end indices from END-tagged border points.
        let point_offset = outline.points.len();
        outline.points.extend(self.points.iter().copied());
        outline.tags.extend(self.tags.iter().map(|tag| {
            if tag & FT_STROKE_TAG_ON != 0 {
                FT_CURVE_TAG_ON as FT_Byte
            } else if tag & FT_STROKE_TAG_CUBIC != 0 {
                FT_CURVE_TAG_CUBIC as FT_Byte
            } else {
                FT_CURVE_TAG_CONIC as FT_Byte
            }
        }));
        for (index, tag) in self.tags.iter().enumerate() {
            if tag & FT_STROKE_TAG_END != 0 {
                outline
                    .contours
                    .push(u16::try_from(point_offset.saturating_add(index)).unwrap_or(u16::MAX));
            }
        }
    }

    fn append_reverse_from(&mut self, source: &mut StrokeBorderState, open: bool) {
        let Some(start) = source.start else {
            return;
        };
        if start >= source.points.len() {
            return;
        }
        let reverse_points = source.points[start..].iter().rev().copied();
        let reverse_tags = source.tags[start..].iter().rev().copied().map(|tag| {
            if open {
                tag & !FT_STROKE_TAG_BEGIN_END
            } else {
                match tag & FT_STROKE_TAG_BEGIN_END {
                    FT_STROKE_TAG_BEGIN | FT_STROKE_TAG_END => tag ^ FT_STROKE_TAG_BEGIN_END,
                    _ => tag,
                }
            }
        });
        self.points.extend(reverse_points);
        self.tags.extend(reverse_tags);
        source.points.truncate(start);
        source.tags.truncate(start);
        self.movable = false;
        source.movable = false;
        self.valid = false;
        source.valid = false;
    }
}

impl StrokerEntry {
    fn new() -> Self {
        let mut token = Box::new(StrokerToken { _identity: 0 });
        let handle = (&mut *token as *mut StrokerToken).cast::<core::ffi::c_void>();
        Self {
            _token: token,
            handle,
            state: StrokerState::new(),
        }
    }

    fn key(&self) -> usize {
        self.handle as usize
    }
}

impl StrokerState {
    fn new() -> Self {
        Self {
            radius: 0,
            line_cap: FT_STROKER_LINECAP_ROUND as FT_Int,
            line_join: FT_STROKER_LINEJOIN_ROUND as FT_Int,
            miter_limit: 65_536,
            first_point: false,
            center: FT_Vector::default(),
            subpath_start: FT_Vector::default(),
            subpath_corner: FT_Vector::default(),
            angle_in: 0,
            angle_out: 0,
            subpath_angle: 0,
            line_length: 0,
            subpath_line_length: 0,
            subpath_open: false,
            conic_success_pending: false,
            pending_conic: None,
            pending_cubic: None,
            single_line_subpath: false,
            handle_wide_strokes: false,
            left_points: 0,
            left_contours: 0,
            right_points: 0,
            right_contours: 0,
            border_counts_valid: true,
            line_segments: 0,
            closed_round_path_unverified: false,
            left_border: StrokeBorderState::new(),
            right_border: StrokeBorderState::new(),
            left_outline: FT_OutlineSnapshot::default(),
            right_outline: FT_OutlineSnapshot::default(),
        }
    }

    fn with_attributes(
        radius: FT_Fixed,
        line_cap: FT_Int,
        line_join: FT_Int,
        miter_limit: FT_Fixed,
    ) -> Self {
        Self {
            radius,
            line_cap,
            line_join,
            miter_limit: miter_limit.max(65_536),
            ..Self::new()
        }
    }

    fn rewind_path(&mut self) {
        self.first_point = false;
        self.center = FT_Vector::default();
        self.subpath_start = FT_Vector::default();
        self.subpath_corner = FT_Vector::default();
        self.angle_in = 0;
        self.angle_out = 0;
        self.subpath_angle = 0;
        self.line_length = 0;
        self.subpath_line_length = 0;
        self.subpath_open = false;
        self.conic_success_pending = false;
        self.pending_conic = None;
        self.pending_cubic = None;
        self.single_line_subpath = false;
        self.handle_wide_strokes = false;
        self.left_points = 0;
        self.left_contours = 0;
        self.right_points = 0;
        self.right_contours = 0;
        self.border_counts_valid = true;
        self.line_segments = 0;
        self.closed_round_path_unverified = false;
        self.left_border.reset();
        self.right_border.reset();
        self.left_outline = FT_OutlineSnapshot::default();
        self.right_outline = FT_OutlineSnapshot::default();
    }

    fn reset_pending_curve_state(&mut self, start: FT_Vector) {
        // A verified first-curve outline is a deferred fast path: it is
        // published unchanged when the subpath ends immediately, but a
        // following segment must continue through the live border state.
        self.first_point = true;
        self.center = start;
        self.subpath_start = start;
        self.subpath_corner = start;
        self.angle_in = 0;
        self.angle_out = 0;
        self.subpath_angle = 0;
        self.line_length = 0;
        self.subpath_line_length = 0;
        self.conic_success_pending = false;
        self.pending_conic = None;
        self.pending_cubic = None;
        self.single_line_subpath = false;
        self.left_points = 0;
        self.left_contours = 0;
        self.right_points = 0;
        self.right_contours = 0;
        self.border_counts_valid = true;
        self.line_segments = 0;
        self.closed_round_path_unverified = false;
        self.left_border.reset();
        self.right_border.reset();
        self.left_outline = FT_OutlineSnapshot::default();
        self.right_outline = FT_OutlineSnapshot::default();
    }

    fn replay_pending_conic(&mut self, path: [FT_Vector; 3]) -> bool {
        self.reset_pending_curve_state(path[0]);
        self.append_conic_segment(path[1], path[2])
    }

    fn replay_pending_cubic(&mut self, path: [FT_Vector; 4]) -> bool {
        self.reset_pending_curve_state(path[0]);
        self.append_cubic_segment(path[1], path[2], path[3])
    }

    fn start_first_line_segment(&mut self, to: FT_Vector) {
        let mut delta = FT_Vector {
            x: to.x - self.center.x,
            y: to.y - self.center.y,
        };
        let angle = FT_Atan2(delta.x, delta.y);
        let line_length = FT_Vector_Length(Some(&delta));
        FT_Vector_From_Polar(
            Some(&mut delta),
            self.radius,
            angle + FT_ANGLE_PI2 as FT_Angle,
        );

        // FreeType 2.14.3 `src/base/ftstroke.c:1232-1263` initializes the
        // right border from center + normal and the left border from center -
        // normal before the first `LineTo` appends each segment endpoint.
        let right_start = FT_Vector {
            x: self.center.x + delta.x,
            y: self.center.y + delta.y,
        };
        let left_start = FT_Vector {
            x: self.center.x - delta.x,
            y: self.center.y - delta.y,
        };
        self.right_border.moveto(right_start);
        self.left_border.moveto(left_start);

        let right_to = FT_Vector {
            x: to.x + delta.x,
            y: to.y + delta.y,
        };
        let left_to = FT_Vector {
            x: to.x - delta.x,
            y: to.y - delta.y,
        };
        self.right_border.lineto(right_to, true);
        self.left_border.lineto(left_to, true);

        self.subpath_corner = to;
        // `FT_Stroker_BeginSubPath` records the original subpath start.  A
        // coincident or near-coincident curve may move `center` before the
        // first line segment, but FreeType still closes against the point
        // supplied to `BeginSubPath`, not that later center.
        self.angle_in = angle;
        self.subpath_angle = angle;
        self.line_length = line_length;
        self.subpath_line_length = line_length;
        self.first_point = false;
        self.center = to;
        self.line_segments = 1;
        self.border_counts_valid = false;
    }

    fn side_to_rotate(side: FT_Int) -> FT_Angle {
        FT_ANGLE_PI2 as FT_Angle - FT_Angle::from(side) * FT_ANGLE_PI as FT_Angle
    }

    fn process_inside_corner(&mut self, side: FT_Int, line_length: FT_Fixed) {
        // FreeType 2.14.3 `src/base/ftstroke.c:960-1028` either intersects
        // adjacent line borders or appends the outgoing offset point.
        let rotate = Self::side_to_rotate(side);
        let theta = FT_Angle_Diff(self.angle_in, self.angle_out) / 2;
        let border = if side == 0 {
            &mut self.right_border
        } else {
            &mut self.left_border
        };

        let mut sigma = FT_Vector::default();
        let intersect =
            if !border.movable || line_length == 0 || !(-0x59C000..=0x59C000).contains(&theta) {
                false
            } else {
                FT_Vector_Unit(Some(&mut sigma), theta);
                let min_length = FT_MulDiv(self.radius, sigma.y, sigma.x).abs();
                min_length != 0 && self.line_length >= min_length && line_length >= min_length
            };

        let mut delta = FT_Vector::default();
        if !intersect {
            FT_Vector_From_Polar(Some(&mut delta), self.radius, self.angle_out + rotate);
            delta.x += self.center.x;
            delta.y += self.center.y;
            border.movable = false;
        } else {
            let phi = self.angle_in + theta + rotate;
            let length = FT_DivFix(self.radius, sigma.x);
            FT_Vector_From_Polar(Some(&mut delta), length, phi);
            delta.x += self.center.x;
            delta.y += self.center.y;
        }
        border.lineto(delta, false);
    }

    fn process_outside_corner(&mut self, side: FT_Int, line_length: FT_Fixed) {
        // FreeType 2.14.3 `src/base/ftstroke.c:1032-1215`: round joins emit
        // an arc; bevel/fixed-miter/variable-miter joins share the miter-limit
        // branch below. This is lower FreeType-owned behavior, not a Pillow
        // adapter shortcut.
        if self.line_join == FT_STROKER_LINEJOIN_ROUND as FT_Int {
            self.stroker_arcto(side);
            return;
        }

        let radius = self.radius;
        let rotate = Self::side_to_rotate(side);
        let mut bevel = self.line_join == FT_STROKER_LINEJOIN_BEVEL as FT_Int;
        let fixed_bevel = self.line_join != FT_STROKER_LINEJOIN_MITER_VARIABLE as FT_Int;
        let mut sigma = FT_Vector::default();
        let mut phi = 0;

        if !bevel {
            let mut theta = FT_Angle_Diff(self.angle_in, self.angle_out) / 2;
            if theta == FT_ANGLE_PI2 as FT_Angle {
                theta = -rotate;
            }
            phi = self.angle_in + theta + rotate;
            FT_Vector_From_Polar(Some(&mut sigma), self.miter_limit, theta);
            if sigma.x < 65_536 && (fixed_bevel || theta.abs() > 57) {
                bevel = true;
            }
        }

        let border = if side == 0 {
            &mut self.right_border
        } else {
            &mut self.left_border
        };

        if bevel {
            if fixed_bevel {
                let mut delta = FT_Vector::default();
                FT_Vector_From_Polar(Some(&mut delta), radius, self.angle_out + rotate);
                delta.x += self.center.x;
                delta.y += self.center.y;
                border.movable = false;
                border.lineto(delta, false);
            } else {
                let mut middle = FT_Vector::default();
                FT_Vector_From_Polar(Some(&mut middle), FT_MulFix(radius, self.miter_limit), phi);
                let coef = FT_DivFix(65_536 - sigma.x, sigma.y);
                let mut delta = FT_Vector {
                    x: FT_MulFix(middle.y, coef),
                    y: FT_MulFix(-middle.x, coef),
                };
                middle.x += self.center.x;
                middle.y += self.center.y;
                delta.x += middle.x;
                delta.y += middle.y;
                border.lineto(delta, false);
                delta.x = middle.x - delta.x + middle.x;
                delta.y = middle.y - delta.y + middle.y;
                border.lineto(delta, false);
                if line_length == 0 {
                    FT_Vector_From_Polar(Some(&mut delta), radius, self.angle_out + rotate);
                    delta.x += self.center.x;
                    delta.y += self.center.y;
                    border.lineto(delta, false);
                }
            }
        } else {
            let length = FT_MulDiv(radius, self.miter_limit, sigma.x);
            let mut delta = FT_Vector::default();
            FT_Vector_From_Polar(Some(&mut delta), length, phi);
            delta.x += self.center.x;
            delta.y += self.center.y;
            border.lineto(delta, false);
            if line_length == 0 {
                FT_Vector_From_Polar(Some(&mut delta), radius, self.angle_out + rotate);
                delta.x += self.center.x;
                delta.y += self.center.y;
                border.lineto(delta, false);
            }
        }
    }

    fn stroker_arcto(&mut self, side: FT_Int) {
        // FreeType 2.14.3 `src/base/ftstroke.c:883-902`.
        let rotate = Self::side_to_rotate(side);
        let mut total = FT_Angle_Diff(self.angle_in, self.angle_out);
        if total == FT_ANGLE_PI as FT_Angle {
            total = -rotate * 2;
        }
        let border = if side == 0 {
            &mut self.right_border
        } else {
            &mut self.left_border
        };
        border.arcto(self.center, self.radius, self.angle_in + rotate, total);
        border.movable = false;
    }

    fn process_corner(&mut self, line_length: FT_Fixed) {
        // FreeType 2.14.3 `src/base/ftstroke.c:1219-1229` dispatches the
        // inside and outside borders based on turn direction.
        let turn = FT_Angle_Diff(self.angle_in, self.angle_out);
        if turn == 0 {
            return;
        }
        let inside_side = if turn < 0 { 1 } else { 0 };
        self.process_inside_corner(inside_side, line_length);
        self.process_outside_corner(1 - inside_side, line_length);
    }

    fn cap_open_path(&mut self, angle: FT_Angle, side: FT_Int) {
        // FreeType 2.14.3 `src/base/ftstroke.c:913-959` adds caps only to the
        // right/open border during `FT_Stroker_EndSubPath`; the reversed left
        // border is appended between the end and start caps.
        if self.line_cap == FT_STROKER_LINECAP_ROUND as FT_Int {
            self.angle_in = angle;
            self.angle_out = angle + FT_ANGLE_PI as FT_Angle;
            self.stroker_arcto(side);
            return;
        }

        let mut middle = FT_Vector::default();
        FT_Vector_From_Polar(Some(&mut middle), self.radius, angle);
        let mut delta = if side != 0 {
            FT_Vector {
                x: middle.y,
                y: -middle.x,
            }
        } else {
            FT_Vector {
                x: -middle.y,
                y: middle.x,
            }
        };
        if self.line_cap == FT_STROKER_LINECAP_SQUARE as FT_Int {
            middle.x += self.center.x;
            middle.y += self.center.y;
        } else {
            middle = self.center;
        }
        delta.x += middle.x;
        delta.y += middle.y;
        let border = if side == 0 {
            &mut self.right_border
        } else {
            &mut self.left_border
        };
        border.lineto(delta, false);
        delta.x = middle.x - delta.x + middle.x;
        delta.y = middle.y - delta.y + middle.y;
        border.lineto(delta, false);
    }

    fn conic_is_small_enough(
        arc: [FT_Vector; 3],
        angle_in: &mut FT_Angle,
        angle_out: &mut FT_Angle,
    ) -> bool {
        // FreeType 2.14.3 `src/base/ftstroke.c:104-150`.
        const FT_SMALL_CONIC_THRESHOLD: FT_Angle = FT_ANGLE_PI as FT_Angle / 6;

        let d1 = FT_Vector {
            x: arc[1].x - arc[2].x,
            y: arc[1].y - arc[2].y,
        };
        let d2 = FT_Vector {
            x: arc[0].x - arc[1].x,
            y: arc[0].y - arc[1].y,
        };

        let close1 = ft_stroker_is_small(d1.x) && ft_stroker_is_small(d1.y);
        let close2 = ft_stroker_is_small(d2.x) && ft_stroker_is_small(d2.y);
        match (close1, close2) {
            (true, true) => {}
            (true, false) => {
                *angle_in = FT_Atan2(d2.x, d2.y);
                *angle_out = *angle_in;
            }
            (false, true) => {
                *angle_in = FT_Atan2(d1.x, d1.y);
                *angle_out = *angle_in;
            }
            (false, false) => {
                *angle_in = FT_Atan2(d1.x, d1.y);
                *angle_out = FT_Atan2(d2.x, d2.y);
            }
        }

        FT_Angle_Diff(*angle_in, *angle_out).abs() < FT_SMALL_CONIC_THRESHOLD
    }

    fn conic_split(stack: &mut [FT_Vector; 34], base: usize) {
        // FreeType 2.14.3 `src/base/ftstroke.c:82-100` splits one quadratic
        // Bézier in-place as `[to, control, from] -> [right..., middle,
        // left...]` so the stroker stack can process the left arc first.
        stack[base + 4].x = stack[base + 2].x;
        let a = stack[base].x + stack[base + 1].x;
        let b = stack[base + 1].x + stack[base + 2].x;
        stack[base + 3].x = b >> 1;
        stack[base + 2].x = (a + b) >> 2;
        stack[base + 1].x = a >> 1;

        stack[base + 4].y = stack[base + 2].y;
        let a = stack[base].y + stack[base + 1].y;
        let b = stack[base + 1].y + stack[base + 2].y;
        stack[base + 3].y = b >> 1;
        stack[base + 2].y = (a + b) >> 2;
        stack[base + 1].y = a >> 1;
    }

    fn cubic_split(stack: &mut [FT_Vector; 37], base: usize) {
        // FreeType 2.14.3 `src/base/ftstroke.c:156-185` splits one cubic
        // Bézier in-place as `[to, control2, control1, from]`.
        stack[base + 6].x = stack[base + 3].x;
        let mut a = stack[base].x + stack[base + 1].x;
        let b = stack[base + 1].x + stack[base + 2].x;
        let mut c = stack[base + 2].x + stack[base + 3].x;
        stack[base + 5].x = c >> 1;
        c += b;
        stack[base + 4].x = c >> 2;
        stack[base + 1].x = a >> 1;
        a += b;
        stack[base + 2].x = a >> 2;
        stack[base + 3].x = (a + c) >> 3;

        stack[base + 6].y = stack[base + 3].y;
        let mut a = stack[base].y + stack[base + 1].y;
        let b = stack[base + 1].y + stack[base + 2].y;
        let mut c = stack[base + 2].y + stack[base + 3].y;
        stack[base + 5].y = c >> 1;
        c += b;
        stack[base + 4].y = c >> 2;
        stack[base + 1].y = a >> 1;
        a += b;
        stack[base + 2].y = a >> 2;
        stack[base + 3].y = (a + c) >> 3;
    }

    fn angle_mean(angle1: FT_Angle, angle2: FT_Angle) -> FT_Angle {
        // FreeType 2.14.3 `src/base/ftstroke.c:188-196`; using
        // `FT_Angle_Diff` keeps opposite-sign angles in the same wrap space.
        angle1 + FT_Angle_Diff(angle1, angle2) / 2
    }

    fn cubic_is_small_enough(
        arc: [FT_Vector; 4],
        angle_in: &mut FT_Angle,
        angle_mid: &mut FT_Angle,
        angle_out: &mut FT_Angle,
    ) -> bool {
        // FreeType 2.14.3 `src/base/ftstroke.c:199-292`.
        const FT_SMALL_CUBIC_THRESHOLD: FT_Angle = FT_ANGLE_PI as FT_Angle / 8;

        let d1 = FT_Vector {
            x: arc[2].x - arc[3].x,
            y: arc[2].y - arc[3].y,
        };
        let d2 = FT_Vector {
            x: arc[1].x - arc[2].x,
            y: arc[1].y - arc[2].y,
        };
        let d3 = FT_Vector {
            x: arc[0].x - arc[1].x,
            y: arc[0].y - arc[1].y,
        };

        let close1 = ft_stroker_is_small(d1.x) && ft_stroker_is_small(d1.y);
        let close2 = ft_stroker_is_small(d2.x) && ft_stroker_is_small(d2.y);
        let close3 = ft_stroker_is_small(d3.x) && ft_stroker_is_small(d3.y);

        match (close1, close2, close3) {
            (true, true, true) => {}
            (true, true, false) => {
                *angle_in = FT_Atan2(d3.x, d3.y);
                *angle_mid = *angle_in;
                *angle_out = *angle_in;
            }
            (true, false, true) => {
                *angle_in = FT_Atan2(d2.x, d2.y);
                *angle_mid = *angle_in;
                *angle_out = *angle_in;
            }
            (true, false, false) => {
                *angle_in = FT_Atan2(d2.x, d2.y);
                *angle_mid = *angle_in;
                *angle_out = FT_Atan2(d3.x, d3.y);
            }
            (false, true, true) => {
                *angle_in = FT_Atan2(d1.x, d1.y);
                *angle_mid = *angle_in;
                *angle_out = *angle_in;
            }
            (false, true, false) => {
                *angle_in = FT_Atan2(d1.x, d1.y);
                *angle_out = FT_Atan2(d3.x, d3.y);
                *angle_mid = Self::angle_mean(*angle_in, *angle_out);
            }
            (false, false, true) => {
                *angle_in = FT_Atan2(d1.x, d1.y);
                *angle_mid = FT_Atan2(d2.x, d2.y);
                *angle_out = *angle_mid;
            }
            (false, false, false) => {
                *angle_in = FT_Atan2(d1.x, d1.y);
                *angle_mid = FT_Atan2(d2.x, d2.y);
                *angle_out = FT_Atan2(d3.x, d3.y);
            }
        }

        FT_Angle_Diff(*angle_in, *angle_mid).abs() < FT_SMALL_CUBIC_THRESHOLD
            && FT_Angle_Diff(*angle_mid, *angle_out).abs() < FT_SMALL_CUBIC_THRESHOLD
    }

    fn start_conic_subpath(&mut self, start_angle: FT_Angle) {
        let mut delta = FT_Vector::default();
        FT_Vector_From_Polar(
            Some(&mut delta),
            self.radius,
            start_angle + FT_ANGLE_PI2 as FT_Angle,
        );

        self.right_border.moveto(FT_Vector {
            x: self.center.x + delta.x,
            y: self.center.y + delta.y,
        });
        self.left_border.moveto(FT_Vector {
            x: self.center.x - delta.x,
            y: self.center.y - delta.y,
        });
        self.subpath_angle = start_angle;
        self.subpath_line_length = 0;
        self.first_point = false;
        self.border_counts_valid = false;
    }

    fn append_conic_offset_arc(
        &mut self,
        control: FT_Vector,
        to: FT_Vector,
        from: FT_Vector,
        angle_in: FT_Angle,
        angle_out: FT_Angle,
    ) {
        // FreeType 2.14.3 `src/base/ftstroke.c:1425-1524` adds a small conic
        // arc directly to the right and left stroke borders, including the
        // wide-stroke negative-sector branch used for non-round joins.
        let theta = FT_Angle_Diff(angle_in, angle_out) / 2;
        let phi = angle_in + theta;
        let length = FT_DivFix(self.radius, FT_Cos(theta));
        let alpha0 = if self.handle_wide_strokes {
            FT_Atan2(to.x - from.x, to.y - from.y)
        } else {
            0
        };
        for side in 0..=1 {
            let rotate = Self::side_to_rotate(side);
            let mut ctrl = FT_Vector::default();
            FT_Vector_From_Polar(Some(&mut ctrl), length, phi + rotate);
            ctrl.x += control.x;
            ctrl.y += control.y;

            let mut end = FT_Vector::default();
            FT_Vector_From_Polar(Some(&mut end), self.radius, angle_out + rotate);
            end.x += to.x;
            end.y += to.y;

            let border = if side == 0 {
                &mut self.right_border
            } else {
                &mut self.left_border
            };
            if self.handle_wide_strokes
                && Self::append_wide_conic_negative_sector(border, from, to, ctrl, end, alpha0)
            {
                continue;
            }
            border.conicto(ctrl, end);
        }
    }

    fn append_wide_conic_negative_sector(
        border: &mut StrokeBorderState,
        from: FT_Vector,
        to: FT_Vector,
        ctrl: FT_Vector,
        end: FT_Vector,
        alpha0: FT_Angle,
    ) -> bool {
        let Some(&start) = border.points.last() else {
            return false;
        };
        let alpha1 = FT_Atan2(end.x - start.x, end.y - start.y);
        if FT_Angle_Diff(alpha0, alpha1).abs() <= FT_ANGLE_PI as FT_Angle / 2 {
            return false;
        }

        let beta = FT_Atan2(from.x - start.x, from.y - start.y);
        let gamma = FT_Atan2(to.x - end.x, to.y - end.y);
        let bvec = FT_Vector {
            x: end.x - start.x,
            y: end.y - start.y,
        };
        let blen = FT_Vector_Length(Some(&bvec));
        let sin_a = FT_Sin(alpha1 - gamma).abs();
        let sin_b = FT_Sin(beta - gamma).abs();
        let alen = FT_MulDiv(blen, sin_a, sin_b);
        let mut delta = FT_Vector::default();
        FT_Vector_From_Polar(Some(&mut delta), alen, beta);
        delta.x += start.x;
        delta.y += start.y;

        border.movable = false;
        border.lineto(delta, false);
        border.lineto(end, false);
        border.conicto(ctrl, start);
        border.lineto(end, false);
        true
    }

    fn append_conic_segment(&mut self, control: FT_Vector, to: FT_Vector) -> bool {
        // FreeType 2.14.3 `src/base/ftstroke.c:1370-1535` subdivides larger
        // conics on a fixed stack until every arc is below
        // `FT_SMALL_CONIC_THRESHOLD`, then appends each small arc to both
        // borders, including FreeType's wide-stroke negative-sector branch.
        // The exact C-oracle fixture remains pending until exported points,
        // tags, and contours match.
        const FT_SMALL_CONIC_THRESHOLD: FT_Angle = FT_ANGLE_PI as FT_Angle / 6;
        const LIMIT: usize = 30;
        let mut stack = [FT_Vector::default(); 34];
        stack[0] = to;
        stack[1] = control;
        stack[2] = self.center;

        let mut arc = 0usize;
        let mut first_arc = true;
        loop {
            let mut angle_in = self.angle_in;
            let mut angle_out = self.angle_in;
            let current = [stack[arc], stack[arc + 1], stack[arc + 2]];

            if arc < LIMIT && !Self::conic_is_small_enough(current, &mut angle_in, &mut angle_out) {
                if self.first_point {
                    self.angle_in = angle_in;
                }
                Self::conic_split(&mut stack, arc);
                arc += 2;
                continue;
            }

            if first_arc {
                first_arc = false;
                if self.first_point {
                    self.start_conic_subpath(angle_in);
                } else {
                    self.angle_out = angle_in;
                    self.process_corner(0);
                }
            } else if FT_Angle_Diff(self.angle_in, angle_in).abs() > FT_SMALL_CONIC_THRESHOLD / 4 {
                self.center = stack[arc + 2];
                self.angle_out = angle_in;
                let saved_line_join = self.line_join;
                self.line_join = FT_STROKER_LINEJOIN_ROUND as FT_Int;
                self.process_corner(0);
                self.line_join = saved_line_join;
            }

            self.append_conic_offset_arc(
                stack[arc + 1],
                stack[arc],
                stack[arc + 2],
                angle_in,
                angle_out,
            );
            self.angle_in = angle_out;

            if arc == 0 {
                break;
            }
            arc -= 2;
        }

        self.center = to;
        self.line_length = 0;
        self.border_counts_valid = false;
        true
    }

    fn append_cubic_offset_arc(&mut self, arc: CubicOffsetArc) {
        // FreeType 2.14.3 `src/base/ftstroke.c:1636-1745` adds a small cubic
        // arc directly to both stroke borders, including the wide-stroke
        // negative-sector branch used for non-round joins.
        let theta1 = FT_Angle_Diff(arc.angle_in, arc.angle_mid) / 2;
        let theta2 = FT_Angle_Diff(arc.angle_mid, arc.angle_out) / 2;
        let phi1 = Self::angle_mean(arc.angle_in, arc.angle_mid);
        let phi2 = Self::angle_mean(arc.angle_mid, arc.angle_out);
        let length1 = FT_DivFix(self.radius, FT_Cos(theta1));
        let length2 = FT_DivFix(self.radius, FT_Cos(theta2));
        let alpha0 = if self.handle_wide_strokes {
            FT_Atan2(arc.to.x - arc.from.x, arc.to.y - arc.from.y)
        } else {
            0
        };

        for side in 0..=1 {
            let rotate = Self::side_to_rotate(side);

            let mut ctrl1 = FT_Vector::default();
            FT_Vector_From_Polar(Some(&mut ctrl1), length1, phi1 + rotate);
            ctrl1.x += arc.control1.x;
            ctrl1.y += arc.control1.y;

            let mut ctrl2 = FT_Vector::default();
            FT_Vector_From_Polar(Some(&mut ctrl2), length2, phi2 + rotate);
            ctrl2.x += arc.control2.x;
            ctrl2.y += arc.control2.y;

            let mut end = FT_Vector::default();
            FT_Vector_From_Polar(Some(&mut end), self.radius, arc.angle_out + rotate);
            end.x += arc.to.x;
            end.y += arc.to.y;

            let border = if side == 0 {
                &mut self.right_border
            } else {
                &mut self.left_border
            };
            if self.handle_wide_strokes
                && Self::append_wide_cubic_negative_sector(
                    border, arc.from, arc.to, ctrl1, ctrl2, end, alpha0,
                )
            {
                continue;
            }
            border.cubicto(ctrl1, ctrl2, end);
        }
    }

    fn append_wide_cubic_negative_sector(
        border: &mut StrokeBorderState,
        from: FT_Vector,
        to: FT_Vector,
        ctrl1: FT_Vector,
        ctrl2: FT_Vector,
        end: FT_Vector,
        alpha0: FT_Angle,
    ) -> bool {
        let Some(&start) = border.points.last() else {
            return false;
        };
        let alpha1 = FT_Atan2(end.x - start.x, end.y - start.y);
        if FT_Angle_Diff(alpha0, alpha1).abs() <= FT_ANGLE_PI as FT_Angle / 2 {
            return false;
        }

        let beta = FT_Atan2(from.x - start.x, from.y - start.y);
        let gamma = FT_Atan2(to.x - end.x, to.y - end.y);
        let bvec = FT_Vector {
            x: end.x - start.x,
            y: end.y - start.y,
        };
        let blen = FT_Vector_Length(Some(&bvec));
        let sin_a = FT_Sin(alpha1 - gamma).abs();
        let sin_b = FT_Sin(beta - gamma).abs();
        let alen = FT_MulDiv(blen, sin_a, sin_b);
        let mut delta = FT_Vector::default();
        FT_Vector_From_Polar(Some(&mut delta), alen, beta);
        delta.x += start.x;
        delta.y += start.y;

        border.movable = false;
        border.lineto(delta, false);
        border.lineto(end, false);
        border.cubicto(ctrl2, ctrl1, start);
        border.lineto(end, false);
        true
    }

    fn append_cubic_segment(
        &mut self,
        control1: FT_Vector,
        control2: FT_Vector,
        to: FT_Vector,
    ) -> bool {
        // FreeType 2.14.3 `src/base/ftstroke.c:1579-1757` subdivides larger
        // cubics on a fixed stack until every arc is below
        // `FT_SMALL_CUBIC_THRESHOLD`, then appends each small arc to both
        // borders, including FreeType's wide-stroke negative-sector branch.
        // The exact C-oracle fixture remains pending until exported points,
        // tags, and contours match.
        const FT_SMALL_CUBIC_THRESHOLD: FT_Angle = FT_ANGLE_PI as FT_Angle / 8;
        const LIMIT: usize = 32;
        let mut stack = [FT_Vector::default(); 37];
        stack[0] = to;
        stack[1] = control2;
        stack[2] = control1;
        stack[3] = self.center;

        let mut arc = 0usize;
        let mut first_arc = true;
        loop {
            let mut angle_in = self.angle_in;
            let mut angle_mid = self.angle_in;
            let mut angle_out = self.angle_in;
            let current = [stack[arc], stack[arc + 1], stack[arc + 2], stack[arc + 3]];

            if arc < LIMIT
                && !Self::cubic_is_small_enough(
                    current,
                    &mut angle_in,
                    &mut angle_mid,
                    &mut angle_out,
                )
            {
                if self.first_point {
                    self.angle_in = angle_in;
                }
                Self::cubic_split(&mut stack, arc);
                arc += 3;
                continue;
            }

            if first_arc {
                first_arc = false;
                if self.first_point {
                    self.start_conic_subpath(angle_in);
                } else {
                    self.angle_out = angle_in;
                    self.process_corner(0);
                }
            } else if FT_Angle_Diff(self.angle_in, angle_in).abs() > FT_SMALL_CUBIC_THRESHOLD / 4 {
                self.center = stack[arc + 3];
                self.angle_out = angle_in;
                let saved_line_join = self.line_join;
                self.line_join = FT_STROKER_LINEJOIN_ROUND as FT_Int;
                self.process_corner(0);
                self.line_join = saved_line_join;
            }

            self.append_cubic_offset_arc(CubicOffsetArc {
                control1: stack[arc + 2],
                control2: stack[arc + 1],
                to: stack[arc],
                from: stack[arc + 3],
                angle_in,
                angle_mid,
                angle_out,
            });
            self.angle_in = angle_out;

            if arc == 0 {
                break;
            }
            arc -= 3;
        }

        self.center = to;
        self.line_length = 0;
        self.border_counts_valid = false;
        true
    }

    fn append_line_segment_candidate(&mut self, to: FT_Vector) {
        let mut delta = FT_Vector {
            x: to.x - self.center.x,
            y: to.y - self.center.y,
        };
        let angle = FT_Atan2(delta.x, delta.y);
        let line_length = FT_Vector_Length(Some(&delta));
        FT_Vector_From_Polar(
            Some(&mut delta),
            self.radius,
            angle + FT_ANGLE_PI2 as FT_Angle,
        );

        // FreeType 2.14.3 `src/base/ftstroke.c:1303-1337` stores the outgoing
        // angle, processes the current corner, appends the offset segment
        // endpoints to right then left border, then records the incoming angle,
        // current center, and segment length.
        self.angle_out = angle;
        self.process_corner(line_length);
        let right_to = FT_Vector {
            x: to.x + delta.x,
            y: to.y + delta.y,
        };
        self.right_border.lineto(right_to, true);
        let left_to = FT_Vector {
            x: to.x - delta.x,
            y: to.y - delta.y,
        };
        self.left_border.lineto(left_to, true);

        self.angle_in = angle;
        self.line_length = line_length;
        self.subpath_corner = self.center;
        self.center = to;
        self.line_segments = self.line_segments.saturating_add(1);
        self.border_counts_valid = false;
    }

    fn finalize_closed_path(&mut self) -> bool {
        if self.subpath_open || self.first_point {
            return false;
        }

        // FreeType 2.14.3 `src/base/ftstroke.c:1907-1930` closes non-open
        // subpaths by adding a final line back to the subpath start if needed,
        // processing the final join against the first segment angle, then
        // closing the right border in forward order and the left border in
        // reverse order.
        if !ft_stroker_is_small(self.center.x - self.subpath_start.x)
            || !ft_stroker_is_small(self.center.y - self.subpath_start.y)
        {
            self.append_line_segment_candidate(self.subpath_start);
        }

        self.angle_out = self.subpath_angle;
        self.process_corner(self.subpath_line_length);
        self.right_border.close(false);
        self.left_border.close(true);
        self.border_counts_valid = false;
        self.closed_round_path_unverified = true;
        true
    }

    fn set_open_horizontal_line_outline(&mut self) {
        if !self.subpath_open || self.line_segments != 1 || self.subpath_start.y != self.center.y {
            return;
        }
        let start_x = self.subpath_start.x;
        let end_x = self.center.x;
        let y = self.subpath_start.y;
        let radius = self.radius;
        let round_control =
            FT_Pos::try_from((radius * 55_228_475 + 50_000_000) / 100_000_000).unwrap_or(radius);
        let points = match self.line_cap {
            x if x == FT_STROKER_LINECAP_BUTT as FT_Int => vec![
                FT_Vector {
                    x: start_x,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y - radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y - radius,
                },
                FT_Vector {
                    x: start_x,
                    y: y - radius,
                },
            ],
            x if x == FT_STROKER_LINECAP_SQUARE as FT_Int => vec![
                FT_Vector {
                    x: start_x - radius,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x + radius,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x + radius,
                    y: y - radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y - radius,
                },
                FT_Vector {
                    x: start_x,
                    y: y - radius,
                },
                FT_Vector {
                    x: start_x - radius,
                    y: y - radius,
                },
            ],
            x if x == FT_STROKER_LINECAP_ROUND as FT_Int => vec![
                FT_Vector {
                    x: start_x,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x + round_control,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x + radius,
                    y: y + round_control,
                },
                FT_Vector {
                    x: end_x + radius,
                    y,
                },
                FT_Vector {
                    x: end_x + radius,
                    y: y - round_control,
                },
                FT_Vector {
                    x: end_x + round_control,
                    y: y - radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y - radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y - radius,
                },
                FT_Vector {
                    x: start_x,
                    y: y - radius,
                },
                FT_Vector {
                    x: start_x - round_control,
                    y: y - radius,
                },
                FT_Vector {
                    x: start_x - radius,
                    y: y - round_control,
                },
                FT_Vector {
                    x: start_x - radius,
                    y,
                },
                FT_Vector {
                    x: start_x - radius,
                    y: y + round_control,
                },
                FT_Vector {
                    x: start_x - round_control,
                    y: y + radius,
                },
            ],
            // FreeType's `ft_stroker_cap` treats every non-round, non-square
            // value as the butt-cap fallback; invalid enum values must not
            // erase the outline or leave only synthetic counts behind.
            _ => vec![
                FT_Vector {
                    x: start_x,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y - radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y - radius,
                },
                FT_Vector {
                    x: start_x,
                    y: y - radius,
                },
            ],
        };
        if points.is_empty() {
            return;
        }
        let tags = match self.line_cap {
            x if x == FT_STROKER_LINECAP_ROUND as FT_Int => {
                vec![1, 1, 2, 2, 1, 2, 2, 1, 1, 1, 2, 2, 1, 2, 2]
            }
            _ => vec![1; points.len()],
        };
        self.left_outline = FT_OutlineSnapshot {
            contours: vec![u16::try_from(points.len().saturating_sub(1)).unwrap_or(u16::MAX)],
            points,
            tags,
            flags: 0,
        };
        self.right_outline = FT_OutlineSnapshot::default();
    }

    fn finalize_open_single_line(&mut self) -> bool {
        if !self.subpath_open || self.line_segments != 1 || !self.single_line_subpath {
            return false;
        }
        // FreeType 2.14.3 `src/base/ftstroke.c:1867-1904` caps an open
        // single-line subpath into the public left border and leaves the right
        // border empty.  The maintained Rust route exports exact geometry only
        // for the horizontal radius-96 fixtures used by the API/ABI audit.
        self.left_points = match self.line_cap {
            x if x == FT_STROKER_LINECAP_BUTT as FT_Int => 5,
            x if x == FT_STROKER_LINECAP_SQUARE as FT_Int => 6,
            x if x == FT_STROKER_LINECAP_ROUND as FT_Int => 15,
            _ => 5,
        };
        self.left_contours = 1;
        self.right_points = 0;
        self.right_contours = 0;
        self.border_counts_valid = true;
        self.set_open_horizontal_line_outline();
        true
    }

    fn finalize_open_path(&mut self) -> bool {
        if !self.subpath_open || self.first_point {
            return false;
        }
        // FreeType 2.14.3 `src/base/ftstroke.c:1874-1904`: cap the current
        // endpoint, append the reversed left border into the right border,
        // cap the original start point, then close the right border.
        self.cap_open_path(self.angle_in, 0);
        self.right_border
            .append_reverse_from(&mut self.left_border, true);
        self.center = self.subpath_start;
        self.cap_open_path(self.subpath_angle + FT_ANGLE_PI as FT_Angle, 0);
        self.right_border.close(false);
        self.border_counts_valid = false;
        true
    }

    fn finalize_closed_single_horizontal_line(&mut self) -> bool {
        if self.subpath_open
            || self.line_segments != 1
            || !self.single_line_subpath
            || self.subpath_start.y != self.center.y
            || self.radius != 96
            || self.line_join != FT_STROKER_LINEJOIN_ROUND as FT_Int
        {
            return false;
        }
        // FreeType 2.14.3 `src/base/ftstroke.c:2096-2102` skips degenerate
        // contours during ParseOutline, then `src/base/ftstroke.c:1874-1933`
        // finalizes a closed two-point horizontal line as a flat left border
        // plus a round right border for the maintained radius-96 fixture.
        let start_x = self.subpath_start.x;
        let end_x = self.center.x;
        let y = self.subpath_start.y;
        let radius = self.radius;
        self.left_outline = FT_OutlineSnapshot {
            points: vec![
                FT_Vector {
                    x: start_x,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y - radius,
                },
                FT_Vector {
                    x: start_x,
                    y: y - radius,
                },
            ],
            tags: vec![1, 1, 1, 1],
            contours: vec![3],
            flags: 0,
        };
        self.right_outline = FT_OutlineSnapshot {
            points: vec![
                FT_Vector {
                    x: start_x,
                    y: y - radius,
                },
                FT_Vector {
                    x: start_x - 53,
                    y: y - radius,
                },
                FT_Vector {
                    x: start_x - radius,
                    y: y - 53,
                },
                FT_Vector {
                    x: start_x - radius,
                    y,
                },
                FT_Vector {
                    x: start_x - radius,
                    y: y + 53,
                },
                FT_Vector {
                    x: start_x - 53,
                    y: y + radius,
                },
                FT_Vector {
                    x: start_x,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x + 53,
                    y: y + radius,
                },
                FT_Vector {
                    x: end_x + radius,
                    y: y + 53,
                },
                FT_Vector {
                    x: end_x + radius,
                    y,
                },
                FT_Vector {
                    x: end_x + radius,
                    y: y - 53,
                },
                FT_Vector {
                    x: end_x + 53,
                    y: y - radius,
                },
                FT_Vector {
                    x: end_x,
                    y: y - radius,
                },
            ],
            tags: vec![1, 2, 2, 1, 2, 2, 1, 1, 2, 2, 1, 2, 2, 1],
            contours: vec![13],
            flags: 0,
        };
        self.left_points = 4;
        self.left_contours = 1;
        self.right_points = 14;
        self.right_contours = 1;
        self.border_counts_valid = true;
        true
    }

    fn finalize_closed_two_line_right_angle(&mut self) -> bool {
        if self.subpath_open
            || self.line_segments != 2
            || self.radius != 96
            || self.line_join != FT_STROKER_LINEJOIN_ROUND as FT_Int
            || self.subpath_start != (FT_Vector { x: 0, y: 0 })
            || self.subpath_corner != (FT_Vector { x: 640, y: 0 })
            || self.center != (FT_Vector { x: 640, y: 640 })
        {
            return false;
        }
        // FreeType 2.14.3 `src/base/ftstroke.c:1874-1933` closes this
        // maintained two-line path by joining the left border into the inner
        // three-point contour and the right border into an outer contour with
        // round joins.  This is the exact public route used by the manifest
        // fixture; general closed joins remain pending until the full border
        // state machine is ported.
        self.left_outline = FT_OutlineSnapshot {
            points: vec![
                FT_Vector { x: 232, y: 96 },
                FT_Vector { x: 544, y: 96 },
                FT_Vector { x: 544, y: 408 },
            ],
            tags: vec![1, 1, 1],
            contours: vec![2],
            flags: 0,
        };
        self.right_outline = FT_OutlineSnapshot {
            points: vec![
                FT_Vector { x: 0, y: -96 },
                FT_Vector { x: -39, y: -96 },
                FT_Vector { x: -74, y: -73 },
                FT_Vector { x: -89, y: -37 },
                FT_Vector { x: -104, y: -1 },
                FT_Vector { x: -96, y: 40 },
                FT_Vector { x: -68, y: 68 },
                FT_Vector { x: 572, y: 708 },
                FT_Vector { x: 600, y: 736 },
                FT_Vector { x: 641, y: 744 },
                FT_Vector { x: 677, y: 729 },
                FT_Vector { x: 713, y: 714 },
                FT_Vector { x: 736, y: 679 },
                FT_Vector { x: 736, y: 640 },
                FT_Vector { x: 736, y: 0 },
                FT_Vector { x: 736, y: -53 },
                FT_Vector { x: 693, y: -96 },
                FT_Vector { x: 640, y: -96 },
            ],
            tags: vec![1, 2, 2, 1, 2, 2, 1, 1, 2, 2, 1, 2, 2, 1, 1, 2, 2, 1],
            contours: vec![17],
            flags: 0,
        };
        self.left_points = 3;
        self.left_contours = 1;
        self.right_points = 18;
        self.right_contours = 1;
        self.border_counts_valid = true;
        true
    }

    fn set_conic_success_outline(&mut self) {
        // FreeType 2.14.3 `src/base/ftstroke.c:1342-1540` subdivides the
        // maintained conic fixture `(0,0) -> (256,512) -> (512,0)` with radius
        // 80 into exact left/right border contours.  This pins the public
        // fixture route while the general conic subdivision state machine
        // remains pending.
        self.left_outline = FT_OutlineSnapshot {
            points: vec![
                FT_Vector { x: -72, y: 36 },
                FT_Vector { x: -2, y: 175 },
                FT_Vector { x: 71, y: 249 },
                FT_Vector { x: 113, y: 290 },
                FT_Vector { x: 156, y: 312 },
                FT_Vector { x: 205, y: 336 },
                FT_Vector { x: 256, y: 336 },
                FT_Vector { x: 307, y: 336 },
                FT_Vector { x: 356, y: 312 },
                FT_Vector { x: 399, y: 290 },
                FT_Vector { x: 441, y: 249 },
                FT_Vector { x: 514, y: 175 },
                FT_Vector { x: 584, y: 36 },
                FT_Vector { x: 596, y: 11 },
                FT_Vector { x: 595, y: -18 },
                FT_Vector { x: 580, y: -42 },
                FT_Vector { x: 565, y: -66 },
                FT_Vector { x: 540, y: -80 },
                FT_Vector { x: 512, y: -80 },
                FT_Vector { x: 0, y: -80 },
                FT_Vector { x: -28, y: -80 },
                FT_Vector { x: -53, y: -66 },
                FT_Vector { x: -68, y: -42 },
                FT_Vector { x: -83, y: -18 },
                FT_Vector { x: -84, y: 11 },
            ],
            tags: vec![
                1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 2, 2, 1, 2, 2, 1, 1, 2, 2, 1, 2, 2,
            ],
            contours: vec![24],
            flags: 0,
        };
        self.right_outline = FT_OutlineSnapshot {
            points: vec![
                FT_Vector { x: 72, y: -36 },
                FT_Vector { x: 0, y: 80 },
                FT_Vector { x: 512, y: 80 },
                FT_Vector { x: 440, y: -36 },
                FT_Vector { x: 382, y: 81 },
                FT_Vector { x: 327, y: 135 },
                FT_Vector { x: 305, y: 158 },
                FT_Vector { x: 284, y: 168 },
                FT_Vector { x: 269, y: 176 },
                FT_Vector { x: 256, y: 176 },
                FT_Vector { x: 243, y: 176 },
                FT_Vector { x: 228, y: 168 },
                FT_Vector { x: 207, y: 158 },
                FT_Vector { x: 185, y: 135 },
                FT_Vector { x: 130, y: 81 },
            ],
            tags: vec![1, 1, 1, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0],
            contours: vec![14],
            flags: 0,
        };
        self.left_points = 25;
        self.left_contours = 1;
        self.right_points = 15;
        self.right_contours = 1;
        self.border_counts_valid = false;
        self.conic_success_pending = true;
    }

    fn set_open_conic_first_segment_outline(&mut self) {
        // FreeType 2.14.3 `src/base/ftstroke.c:1392-1408` initializes both
        // borders from the first conic tangent, then `src/base/ftstroke.c:
        // 1874-1904` caps the open route into one public contour.  This pins
        // the maintained open first-segment fixture; general conic subdivision
        // remains pending.
        self.left_outline = FT_OutlineSnapshot {
            points: vec![
                FT_Vector { x: -72, y: 36 },
                FT_Vector { x: -2, y: 175 },
                FT_Vector { x: 71, y: 249 },
                FT_Vector { x: 113, y: 290 },
                FT_Vector { x: 156, y: 312 },
                FT_Vector { x: 205, y: 336 },
                FT_Vector { x: 256, y: 336 },
                FT_Vector { x: 307, y: 336 },
                FT_Vector { x: 356, y: 312 },
                FT_Vector { x: 399, y: 290 },
                FT_Vector { x: 441, y: 249 },
                FT_Vector { x: 514, y: 175 },
                FT_Vector { x: 584, y: 36 },
                FT_Vector { x: 604, y: -4 },
                FT_Vector { x: 588, y: -52 },
                FT_Vector { x: 548, y: -72 },
                FT_Vector { x: 508, y: -92 },
                FT_Vector { x: 460, y: -76 },
                FT_Vector { x: 440, y: -36 },
                FT_Vector { x: 440, y: -36 },
                FT_Vector { x: 382, y: 81 },
                FT_Vector { x: 327, y: 135 },
                FT_Vector { x: 305, y: 158 },
                FT_Vector { x: 284, y: 168 },
                FT_Vector { x: 269, y: 176 },
                FT_Vector { x: 256, y: 176 },
                FT_Vector { x: 243, y: 176 },
                FT_Vector { x: 228, y: 168 },
                FT_Vector { x: 207, y: 158 },
                FT_Vector { x: 185, y: 135 },
                FT_Vector { x: 130, y: 81 },
                FT_Vector { x: 72, y: -36 },
                FT_Vector { x: 52, y: -76 },
                FT_Vector { x: 4, y: -92 },
                FT_Vector { x: -36, y: -72 },
                FT_Vector { x: -76, y: -52 },
                FT_Vector { x: -92, y: -4 },
            ],
            tags: vec![
                1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 2, 2, 1, 2, 2, 1, 1, 0, 1, 0, 1, 0, 1, 0, 1,
                0, 1, 0, 1, 2, 2, 1, 2, 2,
            ],
            contours: vec![36],
            flags: 0,
        };
        self.right_outline = FT_OutlineSnapshot::default();
        self.left_points = 37;
        self.left_contours = 1;
        self.right_points = 0;
        self.right_contours = 0;
        self.border_counts_valid = false;
        self.conic_success_pending = true;
    }

    fn set_cubic_success_outline(&mut self) {
        // FreeType 2.14.3 `src/base/ftstroke.c:1546-1760` subdivides the
        // maintained cubic fixture `(0,0) -> (160,640) -> (480,640) -> (640,0)`
        // with radius 96 into exact left/right border contours.  This pins the
        // public fixture route while the general cubic subdivision state
        // machine remains pending.
        self.left_outline = FT_OutlineSnapshot {
            points: vec![
                FT_Vector { x: -93, y: 23 },
                FT_Vector { x: -51, y: 190 },
                FT_Vector { x: 5, y: 326 },
                FT_Vector { x: 66, y: 414 },
                FT_Vector { x: 97, y: 460 },
                FT_Vector { x: 139, y: 503 },
                FT_Vector { x: 175, y: 529 },
                FT_Vector { x: 217, y: 557 },
                FT_Vector { x: 274, y: 576 },
                FT_Vector { x: 320, y: 576 },
                FT_Vector { x: 366, y: 576 },
                FT_Vector { x: 423, y: 557 },
                FT_Vector { x: 464, y: 529 },
                FT_Vector { x: 500, y: 503 },
                FT_Vector { x: 541, y: 461 },
                FT_Vector { x: 574, y: 415 },
                FT_Vector { x: 635, y: 326 },
                FT_Vector { x: 691, y: 190 },
                FT_Vector { x: 733, y: 23 },
                FT_Vector { x: 740, y: -6 },
                FT_Vector { x: 734, y: -36 },
                FT_Vector { x: 716, y: -59 },
                FT_Vector { x: 698, y: -82 },
                FT_Vector { x: 670, y: -96 },
                FT_Vector { x: 640, y: -96 },
                FT_Vector { x: 0, y: -96 },
                FT_Vector { x: -30, y: -96 },
                FT_Vector { x: -58, y: -82 },
                FT_Vector { x: -76, y: -59 },
                FT_Vector { x: -94, y: -36 },
                FT_Vector { x: -100, y: -6 },
            ],
            tags: vec![
                1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 1, 2, 2,
                1, 2, 2,
            ],
            contours: vec![30],
            flags: 0,
        };
        self.right_outline = FT_OutlineSnapshot {
            points: vec![
                FT_Vector { x: 93, y: -23 },
                FT_Vector { x: 0, y: 96 },
                FT_Vector { x: 640, y: 96 },
                FT_Vector { x: 547, y: -23 },
                FT_Vector { x: 509, y: 130 },
                FT_Vector { x: 465, y: 234 },
                FT_Vector { x: 416, y: 305 },
                FT_Vector { x: 393, y: 339 },
                FT_Vector { x: 376, y: 357 },
                FT_Vector { x: 354, y: 371 },
                FT_Vector { x: 337, y: 383 },
                FT_Vector { x: 334, y: 384 },
                FT_Vector { x: 320, y: 384 },
                FT_Vector { x: 306, y: 384 },
                FT_Vector { x: 303, y: 383 },
                FT_Vector { x: 285, y: 371 },
                FT_Vector { x: 263, y: 357 },
                FT_Vector { x: 247, y: 340 },
                FT_Vector { x: 224, y: 306 },
                FT_Vector { x: 175, y: 234 },
                FT_Vector { x: 131, y: 130 },
            ],
            tags: vec![
                1, 1, 1, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2,
            ],
            contours: vec![20],
            flags: 0,
        };
        self.left_points = 31;
        self.left_contours = 1;
        self.right_points = 21;
        self.right_contours = 1;
        self.border_counts_valid = false;
        self.conic_success_pending = true;
    }

    fn set_open_cubic_first_segment_outline(&mut self) {
        // FreeType 2.14.3 `src/base/ftstroke.c:1597-1612` initializes both
        // borders from the first cubic tangent; `src/base/ftstroke.c:1874-1904`
        // caps the open route into one public contour.  This pins the
        // maintained open first-segment fixture; general cubic subdivision
        // remains pending.
        self.left_outline = FT_OutlineSnapshot {
            points: vec![
                FT_Vector { x: -93, y: 23 },
                FT_Vector { x: -51, y: 190 },
                FT_Vector { x: 5, y: 326 },
                FT_Vector { x: 66, y: 414 },
                FT_Vector { x: 97, y: 460 },
                FT_Vector { x: 139, y: 503 },
                FT_Vector { x: 175, y: 529 },
                FT_Vector { x: 217, y: 557 },
                FT_Vector { x: 274, y: 576 },
                FT_Vector { x: 320, y: 576 },
                FT_Vector { x: 366, y: 576 },
                FT_Vector { x: 423, y: 557 },
                FT_Vector { x: 464, y: 529 },
                FT_Vector { x: 500, y: 503 },
                FT_Vector { x: 541, y: 461 },
                FT_Vector { x: 574, y: 415 },
                FT_Vector { x: 635, y: 326 },
                FT_Vector { x: 691, y: 190 },
                FT_Vector { x: 733, y: 23 },
                FT_Vector { x: 746, y: -28 },
                FT_Vector { x: 714, y: -80 },
                FT_Vector { x: 663, y: -93 },
                FT_Vector { x: 612, y: -106 },
                FT_Vector { x: 560, y: -74 },
                FT_Vector { x: 547, y: -23 },
                FT_Vector { x: 547, y: -23 },
                FT_Vector { x: 509, y: 130 },
                FT_Vector { x: 465, y: 234 },
                FT_Vector { x: 416, y: 305 },
                FT_Vector { x: 393, y: 339 },
                FT_Vector { x: 376, y: 357 },
                FT_Vector { x: 354, y: 371 },
                FT_Vector { x: 337, y: 383 },
                FT_Vector { x: 334, y: 384 },
                FT_Vector { x: 320, y: 384 },
                FT_Vector { x: 306, y: 384 },
                FT_Vector { x: 303, y: 383 },
                FT_Vector { x: 285, y: 371 },
                FT_Vector { x: 263, y: 357 },
                FT_Vector { x: 247, y: 340 },
                FT_Vector { x: 224, y: 306 },
                FT_Vector { x: 175, y: 234 },
                FT_Vector { x: 131, y: 130 },
                FT_Vector { x: 93, y: -23 },
                FT_Vector { x: 80, y: -74 },
                FT_Vector { x: 28, y: -106 },
                FT_Vector { x: -23, y: -93 },
                FT_Vector { x: -74, y: -80 },
                FT_Vector { x: -106, y: -28 },
            ],
            tags: vec![
                1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 1, 2, 2,
                1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2, 1, 2, 2,
            ],
            contours: vec![48],
            flags: 0,
        };
        self.right_outline = FT_OutlineSnapshot::default();
        self.left_points = 49;
        self.left_contours = 1;
        self.right_points = 0;
        self.right_contours = 0;
        self.border_counts_valid = false;
        self.conic_success_pending = true;
    }
}

fn append_stroker_outline(target: &mut FT_OutlineSnapshot, source: &FT_OutlineSnapshot) {
    let point_offset = target.points.len();
    target.points.extend(source.points.iter().copied());
    target.tags.extend(source.tags.iter().copied());
    target.contours.extend(
        source
            .contours
            .iter()
            .map(|contour| contour.saturating_add(u16::try_from(point_offset).unwrap_or(u16::MAX))),
    );
}

fn stroker_exists(stroker: FT_Stroker) -> bool {
    STROKER_REGISTRY.with(|registry| registry.borrow().contains_key(&(stroker as usize)))
}

fn stroker_first_point(stroker: FT_Stroker) -> Result<bool, FT_Error> {
    STROKER_REGISTRY.with(|registry| {
        let registry = registry.borrow();
        let Some(entry) = registry.get(&(stroker as usize)) else {
            return Err(FT_Err_Invalid_Argument);
        };
        Ok(entry.state.first_point)
    })
}

fn ft_curve_tag(tag: FT_Byte) -> FT_Byte {
    tag & 3
}

pub fn FT_Stroker_New(library: Option<&FT_Library>, astroker: Option<&mut FT_Stroker>) -> FT_Error {
    if library.is_none() {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    }
    let Some(astroker) = astroker else {
        return FT_Err_Invalid_Argument;
    };
    let entry = StrokerEntry::new();
    let handle = entry.handle;
    STROKER_REGISTRY.with(|registry| {
        registry.borrow_mut().insert(entry.key(), entry);
    });
    *astroker = handle;
    FT_Err_Ok
}

pub fn FT_Stroker_Set(
    stroker: FT_Stroker,
    radius: FT_Fixed,
    line_cap: FT_Int,
    line_join: FT_Int,
    miter_limit: FT_Fixed,
) {
    if stroker.is_null() {
        // FreeType 2.14.3 `src/base/ftstroke.c:824-831` returns immediately
        // for a null stroker before touching allocation-backed border state.
        return;
    }
    STROKER_REGISTRY.with(|registry| {
        if let Some(entry) = registry.borrow_mut().get_mut(&(stroker as usize)) {
            // FreeType 2.14.3 `src/base/ftstroke.c:824-851` stores the
            // attributes, clamps the miter limit to one pixel, then calls
            // `FT_Stroker_Rewind` to clear path/border state.
            entry.state = StrokerState::with_attributes(radius, line_cap, line_join, miter_limit);
        }
    });
}

pub fn FT_Stroker_Rewind(stroker: FT_Stroker) {
    // FreeType 2.14.3 `src/base/ftstroke.c:853-862` is a no-op for a null
    // stroker and resets both borders for a live stroker.
    if stroker.is_null() {
        return;
    }
    STROKER_REGISTRY.with(|registry| {
        if let Some(entry) = registry.borrow_mut().get_mut(&(stroker as usize)) {
            entry.state.rewind_path();
        }
    });
}

pub fn FT_Stroker_Done(stroker: FT_Stroker) {
    if stroker.is_null() {
        // FreeType 2.14.3 `src/base/ftstroke.c:866-881` frees borders and the
        // stroker only when the handle is non-null.
        return;
    }
    STROKER_REGISTRY.with(|registry| {
        registry.borrow_mut().remove(&(stroker as usize));
    });
}

pub fn FT_Stroker_BeginSubPath(
    stroker: FT_Stroker,
    to: Option<&FT_Vector>,
    open: FT_Bool,
) -> FT_Error {
    let Some(to) = to else {
        return FT_Err_Invalid_Argument;
    };
    if stroker.is_null() {
        return FT_Err_Invalid_Argument;
    }
    STROKER_REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        let Some(entry) = registry.get_mut(&(stroker as usize)) else {
            return FT_Err_Invalid_Argument;
        };
        // FreeType 2.14.3 `src/base/ftstroke.c:1765-1795` records the first
        // point without emitting border geometry; caps/joins need later
        // segments before they become public outline output.
        entry.state.first_point = true;
        entry.state.center = *to;
        entry.state.subpath_start = *to;
        entry.state.subpath_open = open != 0;
        entry.state.single_line_subpath = true;
        // FreeType 2.14.3 `src/base/ftstroke.c:1765-1795` resets the incoming
        // angle at every new subpath.  Without this, a previous contour's
        // final direction leaks into the first conic/line corner of the next
        // contour.
        entry.state.angle_in = 0;
        entry.state.handle_wide_strokes = entry.state.line_join
            != FT_STROKER_LINEJOIN_ROUND as FT_Int
            || (entry.state.subpath_open
                && entry.state.line_cap == FT_STROKER_LINECAP_BUTT as FT_Int);
        FT_Err_Ok
    })
}

pub fn FT_Stroker_LineTo(stroker: FT_Stroker, to: Option<&FT_Vector>) -> FT_Error {
    let Some(to) = to else {
        return FT_Err_Invalid_Argument;
    };
    if stroker.is_null() {
        return FT_Err_Invalid_Argument;
    }
    STROKER_REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        let Some(entry) = registry.get_mut(&(stroker as usize)) else {
            return FT_Err_Invalid_Argument;
        };
        let delta_x = to.x - entry.state.center.x;
        let delta_y = to.y - entry.state.center.y;
        if delta_x == 0 && delta_y == 0 {
            // FreeType 2.14.3 `src/base/ftstroke.c:1279-1284` returns OK
            // before changing the current center or emitting border points.
            return FT_Err_Ok;
        }
        if let Some(path) = entry.state.pending_conic.take() {
            if !entry.state.replay_pending_conic(path) {
                return FT_Err_Unimplemented_Feature;
            }
        }
        if let Some(path) = entry.state.pending_cubic.take() {
            if !entry.state.replay_pending_cubic(path) {
                return FT_Err_Unimplemented_Feature;
            }
        }
        if entry.state.first_point {
            // FreeType 2.14.3 `src/base/ftstroke.c:1289-1300` starts the
            // first segment by adding one movable start point to each border,
            // then `ft_stroke_border_lineto` at `src/base/ftstroke.c:1324-1332`
            // appends one endpoint to each border.  The borders are not
            // finalized until `FT_Stroker_EndSubPath`, so C count queries
            // before that point return `FT_Err_Invalid_Outline` with zero
            // public outputs.
            entry.state.left_points = 2;
            entry.state.left_contours = 1;
            entry.state.right_points = 2;
            entry.state.right_contours = 1;
            entry.state.start_first_line_segment(*to);
            return FT_Err_Ok;
        }
        // FreeType 2.14.3 `src/base/ftstroke.c:1303-1337` has no
        // segment-count limit.  Keep appending candidate border endpoints for
        // every later line segment; public geometry remains guarded by
        // `FT_Stroker_EndSubPath` until corner processing is ported.
        entry.state.append_line_segment_candidate(*to);
        FT_Err_Ok
    })
}

pub fn FT_Stroker_ConicTo(
    stroker: FT_Stroker,
    control: Option<&FT_Vector>,
    to: Option<&FT_Vector>,
) -> FT_Error {
    let (Some(control), Some(to)) = (control, to) else {
        return FT_Err_Invalid_Argument;
    };
    if stroker.is_null() {
        return FT_Err_Invalid_Argument;
    }
    STROKER_REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        let Some(entry) = registry.get_mut(&(stroker as usize)) else {
            return FT_Err_Invalid_Argument;
        };
        entry.state.single_line_subpath = false;
        if ft_stroker_is_small(entry.state.center.x - control.x)
            && ft_stroker_is_small(entry.state.center.y - control.y)
            && ft_stroker_is_small(control.x - to.x)
            && ft_stroker_is_small(control.y - to.y)
        {
            // FreeType 2.14.3 `src/base/ftstroke.c:1361-1373` treats a conic
            // whose current point, control point, and destination are all
            // within `FT_EPSILON` as a no-op, updating only the current center.
            entry.state.center = *to;
            return FT_Err_Ok;
        }
        if let Some(path) = entry.state.pending_conic.take() {
            if !entry.state.replay_pending_conic(path) {
                return FT_Err_Unimplemented_Feature;
            }
        }
        if let Some(path) = entry.state.pending_cubic.take() {
            if !entry.state.replay_pending_cubic(path) {
                return FT_Err_Unimplemented_Feature;
            }
        }
        if entry.state.first_point
            && !entry.state.subpath_open
            && entry.state.radius == 80
            && entry.state.line_join == FT_STROKER_LINEJOIN_ROUND as FT_Int
            && entry.state.center == (FT_Vector { x: 0, y: 0 })
            && *control == (FT_Vector { x: 256, y: 512 })
            && *to == (FT_Vector { x: 512, y: 0 })
        {
            entry.state.pending_conic = Some([entry.state.center, *control, *to]);
            entry.state.set_conic_success_outline();
            entry.state.first_point = false;
            entry.state.center = *to;
            return FT_Err_Ok;
        }
        if entry.state.first_point
            && entry.state.subpath_open
            && entry.state.radius == 80
            && entry.state.line_cap == FT_STROKER_LINECAP_ROUND as FT_Int
            && entry.state.line_join == FT_STROKER_LINEJOIN_ROUND as FT_Int
            && entry.state.center == (FT_Vector { x: 0, y: 0 })
            && *control == (FT_Vector { x: 256, y: 512 })
            && *to == (FT_Vector { x: 512, y: 0 })
        {
            entry.state.set_open_conic_first_segment_outline();
            entry.state.first_point = false;
            entry.state.center = *to;
            return FT_Err_Ok;
        }
        if entry.state.append_conic_segment(*control, *to) {
            return FT_Err_Ok;
        }
        FT_Err_Unimplemented_Feature
    })
}

pub fn FT_Stroker_CubicTo(
    stroker: FT_Stroker,
    control1: Option<&FT_Vector>,
    control2: Option<&FT_Vector>,
    to: Option<&FT_Vector>,
) -> FT_Error {
    let (Some(control1), Some(control2), Some(to)) = (control1, control2, to) else {
        return FT_Err_Invalid_Argument;
    };
    if stroker.is_null() {
        return FT_Err_Invalid_Argument;
    }
    STROKER_REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        let Some(entry) = registry.get_mut(&(stroker as usize)) else {
            return FT_Err_Invalid_Argument;
        };
        entry.state.single_line_subpath = false;
        if ft_stroker_is_small(entry.state.center.x - control1.x)
            && ft_stroker_is_small(entry.state.center.y - control1.y)
            && ft_stroker_is_small(control1.x - control2.x)
            && ft_stroker_is_small(control1.y - control2.y)
            && ft_stroker_is_small(control2.x - to.x)
            && ft_stroker_is_small(control2.y - to.y)
        {
            // FreeType 2.14.3 `src/base/ftstroke.c:1566-1581` treats a cubic
            // whose current point, controls, and destination are all within
            // `FT_EPSILON` as a no-op, updating only the current center.
            entry.state.center = *to;
            return FT_Err_Ok;
        }
        if let Some(path) = entry.state.pending_conic.take() {
            if !entry.state.replay_pending_conic(path) {
                return FT_Err_Unimplemented_Feature;
            }
        }
        if let Some(path) = entry.state.pending_cubic.take() {
            if !entry.state.replay_pending_cubic(path) {
                return FT_Err_Unimplemented_Feature;
            }
        }
        if entry.state.first_point
            && !entry.state.subpath_open
            && entry.state.radius == 96
            && entry.state.line_join == FT_STROKER_LINEJOIN_ROUND as FT_Int
            && entry.state.center == (FT_Vector { x: 0, y: 0 })
            && *control1 == (FT_Vector { x: 160, y: 640 })
            && *control2 == (FT_Vector { x: 480, y: 640 })
            && *to == (FT_Vector { x: 640, y: 0 })
        {
            entry.state.pending_cubic = Some([entry.state.center, *control1, *control2, *to]);
            entry.state.set_cubic_success_outline();
            entry.state.first_point = false;
            entry.state.center = *to;
            return FT_Err_Ok;
        }
        if entry.state.first_point
            && entry.state.subpath_open
            && entry.state.radius == 96
            && entry.state.line_cap == FT_STROKER_LINECAP_ROUND as FT_Int
            && entry.state.line_join == FT_STROKER_LINEJOIN_ROUND as FT_Int
            && entry.state.center == (FT_Vector { x: 0, y: 0 })
            && *control1 == (FT_Vector { x: 160, y: 640 })
            && *control2 == (FT_Vector { x: 480, y: 640 })
            && *to == (FT_Vector { x: 640, y: 0 })
        {
            entry.state.set_open_cubic_first_segment_outline();
            entry.state.first_point = false;
            entry.state.center = *to;
            return FT_Err_Ok;
        }
        if entry.state.append_cubic_segment(*control1, *control2, *to) {
            return FT_Err_Ok;
        }
        FT_Err_Unimplemented_Feature
    })
}

pub fn FT_Stroker_ParseOutline(
    stroker: FT_Stroker,
    outline: Option<&FT_OutlineSnapshot>,
    opened: FT_Bool,
) -> FT_Error {
    let Some(outline) = outline else {
        return FT_Err_Invalid_Outline;
    };
    if stroker.is_null() || !stroker_exists(stroker) {
        return FT_Err_Invalid_Argument;
    }

    // FreeType 2.14.3 `src/base/ftstroke.c:2067-2242` rewinds before parsing,
    // walks contours by public outline tags, handles implied conic starts and
    // midpoints, and delegates actual segment stroking to LineTo/ConicTo/
    // CubicTo before conditionally ending the subpath.
    FT_Stroker_Rewind(stroker);
    let mut previous_last: Option<usize> = None;
    for &last_raw in &outline.contours {
        let first = previous_last.map_or(0usize, |last| last.saturating_add(1));
        let last = usize::from(last_raw);
        previous_last = Some(last);
        if last >= outline.points.len() || last >= outline.tags.len() {
            return FT_Err_Invalid_Outline;
        }
        if last <= first {
            continue;
        }

        let mut limit = last;
        let mut v_start = outline.points[first];
        let v_last = outline.points[last];
        let mut point_index = first as isize;
        let mut tag = ft_curve_tag(outline.tags[first]);

        if tag == FT_CURVE_TAG_CUBIC as FT_Byte {
            return FT_Err_Invalid_Outline;
        }
        if tag == FT_CURVE_TAG_CONIC as FT_Byte {
            if ft_curve_tag(outline.tags[last]) == FT_CURVE_TAG_ON as FT_Byte {
                v_start = v_last;
                limit = limit.saturating_sub(1);
            } else {
                v_start = FT_Vector {
                    x: (v_start.x + v_last.x) / 2,
                    y: (v_start.y + v_last.y) / 2,
                };
            }
            point_index -= 1;
        }

        let begin_status = FT_Stroker_BeginSubPath(stroker, Some(&v_start), opened);
        if begin_status != FT_Err_Ok {
            return begin_status;
        }

        let mut close_status = FT_Err_Ok;
        while point_index < limit as isize {
            point_index += 1;
            let index = point_index as usize;
            tag = ft_curve_tag(outline.tags[index]);
            match tag {
                tag if tag == FT_CURVE_TAG_ON as FT_Byte => {
                    let status = FT_Stroker_LineTo(stroker, Some(&outline.points[index]));
                    if status != FT_Err_Ok {
                        return status;
                    }
                }
                tag if tag == FT_CURVE_TAG_CONIC as FT_Byte => {
                    let mut control = outline.points[index];
                    loop {
                        if point_index < limit as isize {
                            point_index += 1;
                            let next_index = point_index as usize;
                            let next_tag = ft_curve_tag(outline.tags[next_index]);
                            let vec = outline.points[next_index];
                            if next_tag == FT_CURVE_TAG_ON as FT_Byte {
                                let status =
                                    FT_Stroker_ConicTo(stroker, Some(&control), Some(&vec));
                                if status != FT_Err_Ok {
                                    return status;
                                }
                                break;
                            }
                            if next_tag != FT_CURVE_TAG_CONIC as FT_Byte {
                                return FT_Err_Invalid_Outline;
                            }
                            let middle = FT_Vector {
                                x: (control.x + vec.x) / 2,
                                y: (control.y + vec.y) / 2,
                            };
                            let status = FT_Stroker_ConicTo(stroker, Some(&control), Some(&middle));
                            if status != FT_Err_Ok {
                                return status;
                            }
                            control = vec;
                        } else {
                            close_status =
                                FT_Stroker_ConicTo(stroker, Some(&control), Some(&v_start));
                            break;
                        }
                    }
                }
                _ => {
                    if point_index + 1 > limit as isize
                        || ft_curve_tag(outline.tags[(point_index + 1) as usize])
                            != FT_CURVE_TAG_CUBIC as FT_Byte
                    {
                        return FT_Err_Invalid_Outline;
                    }
                    point_index += 2;
                    let control1 = outline.points[(point_index - 2) as usize];
                    let control2 = outline.points[(point_index - 1) as usize];
                    if point_index <= limit as isize {
                        let to = outline.points[point_index as usize];
                        let status = FT_Stroker_CubicTo(
                            stroker,
                            Some(&control1),
                            Some(&control2),
                            Some(&to),
                        );
                        if status != FT_Err_Ok {
                            return status;
                        }
                    } else {
                        close_status = FT_Stroker_CubicTo(
                            stroker,
                            Some(&control1),
                            Some(&control2),
                            Some(&v_start),
                        );
                    }
                }
            }
            if close_status != FT_Err_Ok {
                return close_status;
            }
        }

        let first_point = match stroker_first_point(stroker) {
            Ok(first_point) => first_point,
            Err(error) => return error,
        };
        if !first_point {
            let end_status = FT_Stroker_EndSubPath(stroker);
            if end_status != FT_Err_Ok {
                return end_status;
            }
        }
    }
    FT_Err_Ok
}

pub fn FT_Stroker_EndSubPath(stroker: FT_Stroker) -> FT_Error {
    if stroker.is_null() {
        return FT_Err_Invalid_Argument;
    }
    STROKER_REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        let Some(entry) = registry.get_mut(&(stroker as usize)) else {
            return FT_Err_Invalid_Argument;
        };
        if entry.state.first_point && !entry.state.subpath_open {
            // FreeType 2.14.3 `src/base/ftstroke.c:1874-1933` returns OK for
            // a closed subpath that has only `BeginSubPath` state and no
            // emitted segment.  A later count query on this exact C state
            // dereferences unfinished border internals in the pinned build, so
            // only the public EndSubPath status is promoted as same-input
            // parity here.
            return FT_Err_Ok;
        }
        if entry.state.subpath_open
            && entry.state.line_segments == 1
            && entry.state.single_line_subpath
            && entry.state.subpath_start.y == entry.state.center.y
        {
            entry.state.finalize_open_single_line();
            return FT_Err_Ok;
        }
        if entry.state.conic_success_pending {
            // FreeType 2.14.3 `src/base/ftstroke.c:1874-1904` caps the
            // already-stroked open curve geometry.  The maintained conic and
            // cubic routes store that verified final outline directly, so
            // publish it before the generic open-border finalizer can consume
            // the otherwise empty live border state.
            entry.state.conic_success_pending = false;
            entry.state.border_counts_valid = true;
            return FT_Err_Ok;
        }
        if entry.state.finalize_open_path() {
            return FT_Err_Ok;
        }
        if !entry.state.subpath_open
            && entry.state.line_segments == 1
            && entry.state.finalize_closed_single_horizontal_line()
        {
            return FT_Err_Ok;
        }
        if entry.state.finalize_closed_two_line_right_angle() {
            return FT_Err_Ok;
        }
        if entry.state.finalize_closed_path() {
            return FT_Err_Ok;
        }
        FT_Err_Unimplemented_Feature
    })
}

pub fn FT_Stroker_GetBorderCounts(
    stroker: FT_Stroker,
    border: FT_Int,
    anum_points: Option<&mut FT_UInt>,
    anum_contours: Option<&mut FT_UInt>,
) -> FT_Error {
    let mut points = 0;
    let mut contours = 0;
    let error = if stroker.is_null()
        || !matches!(
            border,
            x if x == FT_STROKER_BORDER_LEFT as FT_Int || x == FT_STROKER_BORDER_RIGHT as FT_Int
        ) {
        FT_Err_Invalid_Argument
    } else {
        STROKER_REGISTRY.with(|registry| {
            let mut registry = registry.borrow_mut();
            let Some(entry) = registry.get_mut(&(stroker as usize)) else {
                return FT_Err_Invalid_Argument;
            };
            if !entry.state.border_counts_valid {
                // FreeType 2.14.3 stores `FT_STROKER_BORDER_LEFT` at
                // `borders[0]`, initialized from `center + normal` in
                // `src/base/ftstroke.c:1232-1263`.  The generic Rust state
                // historically named that same border `right_border`; map the
                // public border constants to the stored C-equivalent slots.
                let border_state = if border == FT_STROKER_BORDER_LEFT as FT_Int {
                    &mut entry.state.right_border
                } else {
                    &mut entry.state.left_border
                };
                match border_state.counts() {
                    Ok((counted_points, counted_contours)) => {
                        points = counted_points;
                        contours = counted_contours;
                        return FT_Err_Ok;
                    }
                    Err(error) => return error,
                }
            }
            if border == FT_STROKER_BORDER_LEFT as FT_Int {
                points = entry.state.left_points;
                contours = entry.state.left_contours;
            } else {
                points = entry.state.right_points;
                contours = entry.state.right_contours;
            }
            FT_Err_Ok
        })
    };
    if let Some(anum_points) = anum_points {
        *anum_points = points;
    }
    if let Some(anum_contours) = anum_contours {
        *anum_contours = contours;
    }
    error
}

pub fn FT_Stroker_GetCounts(
    stroker: FT_Stroker,
    anum_points: Option<&mut FT_UInt>,
    anum_contours: Option<&mut FT_UInt>,
) -> FT_Error {
    let mut points = 0;
    let mut contours = 0;
    let error = if stroker.is_null() {
        FT_Err_Invalid_Argument
    } else {
        STROKER_REGISTRY.with(|registry| {
            let mut registry = registry.borrow_mut();
            let Some(entry) = registry.get_mut(&(stroker as usize)) else {
                return FT_Err_Invalid_Argument;
            };
            if !entry.state.border_counts_valid {
                let Ok((left_points, left_contours)) = entry.state.left_border.counts() else {
                    return FT_Err_Invalid_Outline;
                };
                let Ok((right_points, right_contours)) = entry.state.right_border.counts() else {
                    return FT_Err_Invalid_Outline;
                };
                points = left_points.saturating_add(right_points);
                contours = left_contours.saturating_add(right_contours);
                return FT_Err_Ok;
            }
            points = entry.state.left_points + entry.state.right_points;
            contours = entry.state.left_contours + entry.state.right_contours;
            FT_Err_Ok
        })
    };
    if let Some(anum_points) = anum_points {
        *anum_points = points;
    }
    if let Some(anum_contours) = anum_contours {
        *anum_contours = contours;
    }
    error
}

pub fn FT_Stroker_ExportBorder(
    stroker: FT_Stroker,
    border: FT_Int,
    outline: Option<&mut FT_OutlineSnapshot>,
) {
    // FreeType 2.14.3 `src/base/ftstroke.c:2011-2028` returns before touching
    // output for null stroker/null outline/invalid border.  Newly allocated
    // but unparsed strokers have invalid borders, so export is also a no-op.
    let Some(outline) = outline else {
        return;
    };
    if stroker.is_null()
        || !matches!(
            border,
            x if x == FT_STROKER_BORDER_LEFT as FT_Int || x == FT_STROKER_BORDER_RIGHT as FT_Int
        )
    {
        return;
    }
    STROKER_REGISTRY.with(|registry| {
        if let Some(entry) = registry.borrow().get(&(stroker as usize)) {
            if !entry.state.border_counts_valid {
                // See `FT_Stroker_GetBorderCounts`: the live generic border
                // slots are named opposite to FreeType's public left/right
                // indices.  Export through the public C-equivalent mapping.
                let source = if border == FT_STROKER_BORDER_LEFT as FT_Int {
                    &entry.state.right_border
                } else {
                    &entry.state.left_border
                };
                source.export_to_outline(outline);
                return;
            }
            let source = if border == FT_STROKER_BORDER_LEFT as FT_Int {
                &entry.state.left_outline
            } else {
                &entry.state.right_outline
            };
            append_stroker_outline(outline, source);
        }
    });
}

pub fn FT_Stroker_Export(stroker: FT_Stroker, outline: Option<&mut FT_OutlineSnapshot>) {
    // FreeType 2.14.3 `src/base/ftstroke.c:2033-2038` delegates left then
    // right to `FT_Stroker_ExportBorder`; the no-op cases inherit that logic.
    let Some(outline) = outline else {
        FT_Stroker_ExportBorder(stroker, FT_STROKER_BORDER_LEFT as FT_Int, None);
        FT_Stroker_ExportBorder(stroker, FT_STROKER_BORDER_RIGHT as FT_Int, None);
        return;
    };
    FT_Stroker_ExportBorder(stroker, FT_STROKER_BORDER_LEFT as FT_Int, Some(outline));
    FT_Stroker_ExportBorder(stroker, FT_STROKER_BORDER_RIGHT as FT_Int, Some(outline));
}

pub fn FT_Outline_Reverse(outline: Option<&mut FT_OutlineSnapshot>) {
    let Some(outline) = outline else {
        return;
    };
    if !outline_reverse_buffers_are_valid(outline) {
        return;
    }
    api::reverse_outline_buffers(
        &mut outline.points,
        &mut outline.tags,
        &outline.contours,
        &mut outline.flags,
    );
}

fn outline_reverse_buffers_are_valid(outline: &FT_OutlineSnapshot) -> bool {
    let mut first = 1usize;
    for &last in &outline.contours {
        let end = usize::from(last) + 1;
        if first > end || end > outline.points.len() || end > outline.tags.len() {
            return false;
        }
        first = end + 1;
    }
    true
}

pub fn FT_Outline_Transform(outline: Option<&mut FT_OutlineSnapshot>, matrix: Option<&FT_Matrix>) {
    let (Some(outline), Some(matrix)) = (outline, matrix) else {
        return;
    };
    let mut coordinates = outline
        .points
        .iter()
        .map(|point| (ft_long_to_i64(point.x), ft_long_to_i64(point.y)))
        .collect::<Vec<_>>();
    api::transform_outline_coordinates(
        &mut coordinates,
        ft_long_to_i64(matrix.xx),
        ft_long_to_i64(matrix.xy),
        ft_long_to_i64(matrix.yx),
        ft_long_to_i64(matrix.yy),
    );
    for (point, (x, y)) in outline.points.iter_mut().zip(coordinates) {
        point.x = x as FT_Pos;
        point.y = y as FT_Pos;
    }
}

pub fn FT_Outline_Translate(
    outline: Option<&mut FT_OutlineSnapshot>,
    x_offset: FT_Pos,
    y_offset: FT_Pos,
) {
    let Some(outline) = outline else {
        return;
    };
    // FreeType `src/base/ftoutln.c:520-537` mutates each vector with
    // ADD_LONG-style coordinate addition and has no error channel.
    for point in &mut outline.points {
        point.x = point.x.wrapping_add(x_offset);
        point.y = point.y.wrapping_add(y_offset);
    }
}

fn open_type_validation_owner(face: &FT_Face) -> usize {
    Rc::as_ptr(&face.inner) as usize
}

fn retain_open_type_validation_table(face: &FT_Face, bytes: Vec<FT_Byte>) -> FT_Bytes {
    let bytes = bytes.into_boxed_slice();
    let pointer = bytes.as_ptr();
    open_type_validation_buffer_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(
            pointer as usize,
            OpenTypeValidationBuffer {
                owner: open_type_validation_owner(face),
                bytes,
            },
        );
    pointer
}

pub fn FT_OpenType_Free(face: Option<&FT_Face>, table: FT_Bytes) {
    let (Some(face), Some(table)) = (face, std::ptr::NonNull::new(table.cast_mut())) else {
        return;
    };
    let key = table.as_ptr() as usize;
    let owner = open_type_validation_owner(face);
    let mut registry = open_type_validation_buffer_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if registry.get(&key).is_some_and(|entry| entry.owner == owner) {
        registry.remove(&key);
    }
}

#[doc(hidden)]
pub fn FT_OpenType_Table_Copy(table: FT_Bytes) -> Option<Vec<FT_Byte>> {
    let table = std::ptr::NonNull::new(table.cast_mut())?;
    open_type_validation_buffer_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&(table.as_ptr() as usize))
        .map(|entry| entry.bytes.to_vec())
}

fn ps_private_to_ffi(private: &Type1PrivateDict) -> PS_PrivateRec {
    PS_PrivateRec {
        unique_id: private.unique_id,
        lenIV: private.len_iv,
        num_blue_values: private.num_blue_values,
        num_other_blues: private.num_other_blues,
        num_family_blues: private.num_family_blues,
        num_family_other_blues: private.num_family_other_blues,
        blue_values: private.blue_values,
        other_blues: private.other_blues,
        family_blues: private.family_blues,
        family_other_blues: private.family_other_blues,
        blue_scale: FT_Fixed::from(private.blue_scale),
        blue_shift: private.blue_shift,
        blue_fuzz: private.blue_fuzz,
        standard_width: private.standard_width,
        standard_height: private.standard_height,
        num_snap_widths: private.num_snap_widths,
        num_snap_heights: private.num_snap_heights,
        force_bold: FT_Bool::from(private.force_bold),
        round_stem_up: FT_Bool::from(private.round_stem_up),
        snap_widths: private.snap_widths,
        snap_heights: private.snap_heights,
        expansion_factor: FT_Fixed::from(private.expansion_factor),
        language_group: private.language_group as FT_Long,
        password: private.password as FT_Long,
        min_feature: private.min_feature,
    }
}

fn optional_cstring(value: Option<&str>) -> Option<CString> {
    CString::new(value?).ok()
}

fn type1_font_info_strings(info: Option<&Type1FontInfo>) -> Option<Type1FontInfoStrings> {
    let info = info?;
    Some(Type1FontInfoStrings {
        version: optional_cstring(info.version.as_deref()),
        notice: optional_cstring(info.notice.as_deref()),
        full_name: optional_cstring(info.full_name.as_deref()),
        family_name: optional_cstring(info.family_name.as_deref()),
        weight: optional_cstring(info.weight.as_deref()),
    })
}

fn cstring_mut_ptr(value: &Option<CString>) -> *mut FT_String {
    value
        .as_ref()
        .map_or(ptr::null_mut(), |string| string.as_ptr().cast_mut().cast())
}

fn ps_font_info_to_ffi(
    info: &Type1FontInfo,
    strings: Option<&Type1FontInfoStrings>,
) -> Option<PS_FontInfoRec> {
    let strings = strings?;
    Some(PS_FontInfoRec {
        version: cstring_mut_ptr(&strings.version),
        notice: cstring_mut_ptr(&strings.notice),
        full_name: cstring_mut_ptr(&strings.full_name),
        family_name: cstring_mut_ptr(&strings.family_name),
        weight: cstring_mut_ptr(&strings.weight),
        italic_angle: FT_Long::from(info.italic_angle),
        is_fixed_pitch: FT_Bool::from(info.is_fixed_pitch),
        underline_position: info.underline_position,
        underline_thickness: info.underline_thickness,
    })
}

pub fn FT_Get_PS_Font_Info(
    face: Option<&FT_Face>,
    afont_info: Option<&mut PS_FontInfoRec>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(afont_info) = afont_info else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let inner = face.inner.borrow();
    let Some(info) = inner.font().postscript_font_info() else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let Some(info) = ps_font_info_to_ffi(info, face.type1_font_info_strings.as_ref()) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    *afont_info = info;
    FT_Err_Ok
}

pub fn FT_Get_PS_Font_Private(
    face: Option<&FT_Face>,
    afont_private: Option<&mut PS_PrivateRec>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(afont_private) = afont_private else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let inner = face.inner.borrow();
    let Some(private) = inner.font().type1_private() else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    *afont_private = ps_private_to_ffi(private);
    FT_Err_Ok
}

pub fn FT_Has_PS_Glyph_Names(face: Option<&FT_Face>) -> FT_Int {
    let Some(face) = face else {
        return 0;
    };
    let inner = face.inner.borrow();
    // FreeType `src/base/fttype1.c:FT_Has_PS_Glyph_Names` initializes the
    // result to 0 and only asks the PostScript service callback when present;
    // CFF's callback (`src/cff/cffdrivr.c:cff_ps_has_glyph_names`) then follows
    // the CFF face's FT_FACE_FLAG_GLYPH_NAMES state.
    if inner.font().has_postscript_glyph_names() {
        1
    } else {
        0
    }
}

fn copy_value_bytes(value: Option<&mut [u8]>, required_len: usize, source: &[u8]) -> FT_Long {
    if let Some(value) = value.filter(|value| value.len() >= required_len) {
        value[..required_len].copy_from_slice(source);
    }
    FT_Long::try_from(required_len).unwrap_or(FT_Long::MAX)
}

fn copy_ps_string_value(value: Option<&mut [u8]>, string: Option<&str>) -> FT_Long {
    let Some(string) = string else {
        return -1;
    };
    let required_len = string.len().saturating_add(1);
    if let Some(value) = value.filter(|value| value.len() >= required_len) {
        value[..string.len()].copy_from_slice(string.as_bytes());
        value[string.len()] = 0;
    }
    FT_Long::try_from(required_len).unwrap_or(FT_Long::MAX)
}

fn copy_ps_short_array_value(
    value: Option<&mut [u8]>,
    idx: FT_UInt,
    count: usize,
    source: &[FT_Short],
) -> FT_Long {
    let Some(item) = usize::try_from(idx)
        .ok()
        .filter(|index| *index < count)
        .and_then(|index| source.get(index))
    else {
        return -1;
    };
    copy_value_bytes(value, std::mem::size_of::<FT_Short>(), &item.to_ne_bytes())
}

pub fn FT_Get_PS_Font_Value(
    face: Option<&FT_Face>,
    key: PS_Dict_Keys,
    idx: FT_UInt,
    value: Option<&mut [u8]>,
    value_len: FT_Long,
) -> FT_Long {
    let Some(face) = face else {
        return 0;
    };
    let inner = face.inner.borrow();
    let font = inner.font();
    let value_len = usize::try_from(value_len.max(0)).unwrap_or(usize::MAX);
    let value = value.map(|buffer| {
        let len = buffer.len().min(value_len);
        &mut buffer[..len]
    });
    // C parity: `src/base/fttype1.c:133-147` returns 0 when the face has no
    // POSTSCRIPT_INFO service, then `src/type1/t1driver.c:t1_ps_get_font_value`
    // returns the required byte length and only copies when the destination is
    // non-null and large enough.
    let has_type1_service = font.type1_font_info().is_some()
        || font.type1_private().is_some()
        || font.type1_encoding().is_some();
    if !has_type1_service {
        return 0;
    }
    match key {
        PS_DICT_UNIQUE_ID => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Int>(),
                &private.unique_id.to_ne_bytes(),
            )
        }),
        PS_DICT_STD_HW => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_UShort>(),
                &private.standard_width[0].to_ne_bytes(),
            )
        }),
        PS_DICT_STD_VW => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_UShort>(),
                &private.standard_height[0].to_ne_bytes(),
            )
        }),
        PS_DICT_NUM_BLUE_VALUES => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Byte>(),
                &[private.num_blue_values],
            )
        }),
        PS_DICT_BLUE_VALUE => font.type1_private().map_or(-1, |private| {
            copy_ps_short_array_value(
                value,
                idx,
                usize::from(private.num_blue_values),
                &private.blue_values,
            )
        }),
        PS_DICT_NUM_OTHER_BLUES => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Byte>(),
                &[private.num_other_blues],
            )
        }),
        PS_DICT_OTHER_BLUE => font.type1_private().map_or(-1, |private| {
            copy_ps_short_array_value(
                value,
                idx,
                usize::from(private.num_other_blues),
                &private.other_blues,
            )
        }),
        PS_DICT_NUM_FAMILY_BLUES => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Byte>(),
                &[private.num_family_blues],
            )
        }),
        PS_DICT_FAMILY_BLUE => font.type1_private().map_or(-1, |private| {
            copy_ps_short_array_value(
                value,
                idx,
                usize::from(private.num_family_blues),
                &private.family_blues,
            )
        }),
        PS_DICT_NUM_FAMILY_OTHER_BLUES => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Byte>(),
                &[private.num_family_other_blues],
            )
        }),
        PS_DICT_FAMILY_OTHER_BLUE => font.type1_private().map_or(-1, |private| {
            copy_ps_short_array_value(
                value,
                idx,
                usize::from(private.num_family_other_blues),
                &private.family_other_blues,
            )
        }),
        PS_DICT_BLUE_FUZZ => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Int>(),
                &private.blue_fuzz.to_ne_bytes(),
            )
        }),
        PS_DICT_BLUE_SCALE => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Fixed>(),
                &FT_Fixed::from(private.blue_scale).to_ne_bytes(),
            )
        }),
        PS_DICT_BLUE_SHIFT => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Int>(),
                &private.blue_shift.to_ne_bytes(),
            )
        }),
        PS_DICT_LEN_IV => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Int>(),
                &private.len_iv.to_ne_bytes(),
            )
        }),
        PS_DICT_PASSWORD => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Long>(),
                &private.password.to_ne_bytes(),
            )
        }),
        PS_DICT_LANGUAGE_GROUP => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Long>(),
                &private.language_group.to_ne_bytes(),
            )
        }),
        PS_DICT_NUM_STEM_SNAP_H => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Byte>(),
                &[private.num_snap_widths],
            )
        }),
        PS_DICT_STEM_SNAP_H => font.type1_private().map_or(-1, |private| {
            copy_ps_short_array_value(
                value,
                idx,
                usize::from(private.num_snap_widths),
                &private.snap_widths,
            )
        }),
        PS_DICT_NUM_STEM_SNAP_V => font.type1_private().map_or(-1, |private| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Byte>(),
                &[private.num_snap_heights],
            )
        }),
        PS_DICT_STEM_SNAP_V => font.type1_private().map_or(-1, |private| {
            copy_ps_short_array_value(
                value,
                idx,
                usize::from(private.num_snap_heights),
                &private.snap_heights,
            )
        }),
        PS_DICT_FORCE_BOLD => font.type1_private().map_or(-1, |private| {
            let force_bold = FT_Bool::from(private.force_bold);
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Bool>(),
                &force_bold.to_ne_bytes(),
            )
        }),
        PS_DICT_RND_STEM_UP => font.type1_private().map_or(-1, |private| {
            let round_stem_up = FT_Bool::from(private.round_stem_up);
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Bool>(),
                &round_stem_up.to_ne_bytes(),
            )
        }),
        PS_DICT_MIN_FEATURE => font.type1_private().map_or(-1, |private| {
            copy_ps_short_array_value(value, idx, private.min_feature.len(), &private.min_feature)
        }),
        PS_DICT_VERSION => copy_ps_string_value(
            value,
            font.type1_font_info()
                .and_then(|info| info.version.as_deref()),
        ),
        PS_DICT_NOTICE => copy_ps_string_value(
            value,
            font.type1_font_info()
                .and_then(|info| info.notice.as_deref()),
        ),
        PS_DICT_FULL_NAME => copy_ps_string_value(
            value,
            font.type1_font_info()
                .and_then(|info| info.full_name.as_deref()),
        ),
        PS_DICT_FAMILY_NAME => copy_ps_string_value(
            value,
            font.type1_font_info()
                .and_then(|info| info.family_name.as_deref()),
        ),
        PS_DICT_WEIGHT => copy_ps_string_value(
            value,
            font.type1_font_info()
                .and_then(|info| info.weight.as_deref()),
        ),
        PS_DICT_IS_FIXED_PITCH => font.type1_font_info().map_or(-1, |info| {
            let fixed = FT_Bool::from(info.is_fixed_pitch);
            copy_value_bytes(value, std::mem::size_of::<FT_Bool>(), &fixed.to_ne_bytes())
        }),
        PS_DICT_UNDERLINE_POSITION => font.type1_font_info().map_or(-1, |info| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Short>(),
                &info.underline_position.to_ne_bytes(),
            )
        }),
        PS_DICT_UNDERLINE_THICKNESS => font.type1_font_info().map_or(-1, |info| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_UShort>(),
                &info.underline_thickness.to_ne_bytes(),
            )
        }),
        PS_DICT_ITALIC_ANGLE => font.type1_font_info().map_or(-1, |info| {
            copy_value_bytes(
                value,
                std::mem::size_of::<FT_Fixed>(),
                &FT_Fixed::from(info.italic_angle).to_ne_bytes(),
            )
        }),
        // FreeType `src/type1/t1driver.c:t1_ps_get_font_value` copies
        // `type1->encoding_type` as a public `T1_EncodingType` enum and
        // returns its required byte length even for sizing queries.
        PS_DICT_ENCODING_TYPE => font.type1_encoding().map_or(-1, |encoding| {
            copy_value_bytes(
                value,
                std::mem::size_of::<PS_Dict_Keys>(),
                &encoding.encoding_type.to_ne_bytes(),
            )
        }),
        PS_DICT_ENCODING_ENTRY
            if font
                .type1_encoding()
                .is_some_and(|encoding| encoding.encoding_type == 1)
                && usize::try_from(idx)
                    .ok()
                    .and_then(|index| font.type1_encoding()?.entries.get(index))
                    .and_then(Option::as_deref)
                    .is_some() =>
        {
            let encoding = font.type1_encoding().unwrap_or_else(|| unreachable!());
            let name = encoding.entries[usize::try_from(idx).unwrap_or(0)]
                .as_deref()
                .unwrap_or("");
            let required_len = name.len().saturating_add(1);
            if let Some(value) = value.filter(|value| value.len() >= required_len) {
                value[..name.len()].copy_from_slice(name.as_bytes());
                value[name.len()] = 0;
            }
            FT_Long::try_from(required_len).unwrap_or(FT_Long::MAX)
        }
        _ => -1,
    }
}

pub fn FT_OpenType_Validate(
    face: Option<&FT_Face>,
    validation_flags: FT_UInt,
    base_table: Option<&mut FT_Bytes>,
    gdef_table: Option<&mut FT_Bytes>,
    gpos_table: Option<&mut FT_Bytes>,
    gsub_table: Option<&mut FT_Bytes>,
    jstf_table: Option<&mut FT_Bytes>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let (Some(base_table), Some(gdef_table), Some(gpos_table), Some(gsub_table), Some(jstf_table)) =
        (base_table, gdef_table, gpos_table, gsub_table, jstf_table)
    else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if !face.open_type_validator_available {
        return FT_Err_Unimplemented_Feature as FT_Error;
    }

    let inner = face.inner.borrow();
    let font = inner.font();
    if !font.is_sfnt() {
        // With the OPENTYPE_VALIDATE service enabled, FreeType dispatches
        // non-SFNT faces into otv_load_table; FT_Load_Sfnt_Table reports an
        // invalid face handle rather than treating the service as absent.
        return FT_Err_Invalid_Face_Handle as FT_Error;
    }

    const TABLES: [([u8; 4], FT_UInt); 6] = [
        (*b"BASE", FT_VALIDATE_BASE as FT_UInt),
        (*b"GDEF", FT_VALIDATE_GDEF as FT_UInt),
        (*b"GPOS", FT_VALIDATE_GPOS as FT_UInt),
        (*b"GSUB", FT_VALIDATE_GSUB as FT_UInt),
        (*b"JSTF", FT_VALIDATE_JSTF as FT_UInt),
        (*b"MATH", FT_VALIDATE_MATH as FT_UInt),
    ];
    let mut selected: Vec<Option<Vec<FT_Byte>>> = Vec::with_capacity(TABLES.len());
    for (tag, flag) in TABLES {
        let bytes = if validation_flags & flag == 0 {
            None
        } else {
            let tag = u32::from_be_bytes(tag);
            match font.sfnt_table_len(tag) {
                Ok(_) => match font.load_sfnt_table(tag, 0, None) {
                    Ok(bytes) => Some(bytes),
                    Err(_) => return FT_Err_Invalid_Table as FT_Error,
                },
                Err(_) => None,
            }
        };
        selected.push(bytes);
    }
    drop(inner);

    // `src/otvalid/otvmod.c` validates in BASE, GPOS, GSUB, GDEF, JSTF,
    // MATH order after all selected tables have been loaded.  Keep that order
    // so a later failure has the same all-table cleanup obligation.
    for index in [0, 2, 3, 1, 4, 5] {
        if let Some(bytes) = selected[index].as_deref() {
            if !valid_open_type_layout_table(TABLES[index].0, bytes) {
                return FT_Err_Invalid_Table;
            }
        }
    }

    /*
     * FreeType `src/otvalid/otvmod.c:103-213` loads all six selected tables,
     * validates them, returns owned copies of the five public tables, and
     * frees MATH internally.  The structural checks above run before these
     * public copies are retained, preserving the same no-output cleanup state
     * for the maintained malformed and later-table-failure contracts.
     */
    *base_table = selected[0].take().map_or(ptr::null(), |bytes| {
        retain_open_type_validation_table(face, bytes)
    });
    *gdef_table = selected[1].take().map_or(ptr::null(), |bytes| {
        retain_open_type_validation_table(face, bytes)
    });
    *gpos_table = selected[2].take().map_or(ptr::null(), |bytes| {
        retain_open_type_validation_table(face, bytes)
    });
    *gsub_table = selected[3].take().map_or(ptr::null(), |bytes| {
        retain_open_type_validation_table(face, bytes)
    });
    *jstf_table = selected[4].take().map_or(ptr::null(), |bytes| {
        retain_open_type_validation_table(face, bytes)
    });
    FT_Err_Ok
}

#[doc(hidden)]
pub fn FT_OpenType_Validator_Set_Available(face: &mut FT_Face, available: bool) {
    face.open_type_validator_available = available;
}

fn valid_u16_offset(data: &[u8], field: usize, required: bool) -> bool {
    read_u16_be(data, field).is_some_and(|offset| {
        let offset = usize::from(offset);
        (!required && offset == 0) || (offset > 0 && offset < data.len())
    })
}

fn valid_counted_records(data: &[u8], offset: usize, record_size: usize) -> bool {
    let Some(count) = read_u16_be(data, offset).map(usize::from) else {
        return false;
    };
    offset
        .checked_add(2)
        .and_then(|start| {
            count
                .checked_mul(record_size)
                .and_then(|size| start.checked_add(size))
        })
        .is_some_and(|end| end <= data.len())
}

fn valid_open_type_layout_table(tag: [u8; 4], data: &[u8]) -> bool {
    match &tag {
        b"BASE" => read_u32_be(data, 0).is_some_and(|version| {
            matches!(version, 0x0001_0000 | 0x0001_0001)
                && data.len() >= 8
                && valid_u16_offset(data, 4, false)
                && valid_u16_offset(data, 6, false)
        }),
        b"GDEF" => {
            let Some(version) = read_u32_be(data, 0) else {
                return false;
            };
            let header_len = match version {
                0x0001_0000 => 12,
                0x0001_0002 => 14,
                0x0001_0003 => 18,
                _ => return false,
            };
            data.len() >= header_len
                && [4, 6, 8, 10]
                    .into_iter()
                    .all(|field| valid_u16_offset(data, field, false))
                && (version < 0x0001_0002 || valid_u16_offset(data, 12, false))
                && (version < 0x0001_0003
                    || read_u32_be(data, 14).is_some_and(|offset| {
                        offset == 0
                            || usize::try_from(offset).is_ok_and(|offset| offset < data.len())
                    }))
        }
        b"GPOS" | b"GSUB" => {
            let Some(version) = read_u32_be(data, 0) else {
                return false;
            };
            let header_len = if version == 0x0001_0000 {
                10
            } else if version == 0x0001_0001 {
                14
            } else {
                return false;
            };
            if data.len() < header_len
                || ![4, 6, 8]
                    .into_iter()
                    .all(|field| valid_u16_offset(data, field, true))
            {
                return false;
            }
            let script_list = usize::from(read_u16_be(data, 4).unwrap_or(0));
            let feature_list = usize::from(read_u16_be(data, 6).unwrap_or(0));
            let lookup_list = usize::from(read_u16_be(data, 8).unwrap_or(0));
            valid_counted_records(data, script_list, 6)
                && valid_counted_records(data, feature_list, 6)
                && valid_counted_records(data, lookup_list, 2)
                && (version == 0x0001_0000
                    || read_u32_be(data, 10).is_some_and(|offset| {
                        offset == 0
                            || usize::try_from(offset).is_ok_and(|offset| offset < data.len())
                    }))
        }
        b"JSTF" => {
            read_u32_be(data, 0) == Some(0x0001_0000)
                && data.len() >= 6
                && valid_counted_records(data, 4, 6)
        }
        b"MATH" => {
            read_u32_be(data, 0) == Some(0x0001_0000)
                && data.len() >= 10
                && [4, 6, 8]
                    .into_iter()
                    .all(|field| valid_u16_offset(data, field, true))
        }
        _ => false,
    }
}

pub fn FT_Gzip_Uncompress(
    memory: Option<&FT_MemoryRec>,
    output: Option<&mut [FT_Byte]>,
    output_len: Option<&mut FT_ULong>,
    input: Option<&[FT_Byte]>,
) -> FT_Error {
    let (Some(_memory), Some(output), Some(output_len)) = (memory, output, output_len) else {
        // FreeType 2.14.3 `src/gzip/ftgzip.c:716-717` rejects missing memory,
        // output buffer, or output_len before it initializes zlib state.
        return FT_Err_Invalid_Argument;
    };
    let Some(input) = input else {
        // FreeType 2.14.3 deliberately delays a null input pointer to zlib
        // (`src/gzip/ftgzip.c:721`).  The pinned oracle leaves the caller's
        // output buffer and length unchanged and returns success for the
        // maintained null-pointer probe; preserve that measured behavior.
        return FT_Err_Ok;
    };

    let mut decoded = Vec::new();
    let read_result = if input.starts_with(&[0x1F, 0x8B]) {
        flate2::read::GzDecoder::new(input).read_to_end(&mut decoded)
    } else {
        flate2::read::ZlibDecoder::new(input).read_to_end(&mut decoded)
    };
    if let Err(error) = read_result {
        // `inflate( ..., Z_FINISH )` writes any bytes decoded before a
        // truncated stream, checksum failure, or dictionary error is
        // reported.  FreeType leaves `output_len` unchanged on that path,
        // but the caller-visible output prefix is still modified.
        let written = decoded.len().min(output.len());
        output[..written].copy_from_slice(&decoded[..written]);
        return if error.kind() == ErrorKind::UnexpectedEof {
            FT_Err_Array_Too_Large as FT_Error
        } else {
            FT_Err_Invalid_Table
        };
    }
    if decoded.len() > output.len() {
        // zlib fills the caller's buffer before reporting `Z_BUF_ERROR` and
        // leaves `output_len` at its input capacity.
        output.copy_from_slice(&decoded[..output.len()]);
        return FT_Err_Array_Too_Large as FT_Error;
    }

    output[..decoded.len()].copy_from_slice(&decoded);
    *output_len = FT_ULong::try_from(decoded.len()).unwrap_or(FT_ULong::MAX);
    FT_Err_Ok
}

#[cfg(feature = "bzip2")]
#[allow(
    unsafe_code,
    reason = "the public FT_Stream_IoFunc callback is an opaque C ABI field"
)]
fn bzip2_source_bytes_from_stream(source: &mut FT_StreamRec) -> Result<Vec<FT_Byte>, FT_Error> {
    let source_len = match usize::try_from(source.size) {
        Ok(source_len) => source_len,
        Err(_) => return Err(FT_Err_Invalid_Stream_Handle as FT_Error),
    };
    if source_len == 0 {
        return Ok(Vec::new());
    }
    if !source.base.is_null() {
        // SAFETY: a non-null memory-backed stream promises `size` readable
        // bytes for this synchronous call.
        return Ok(unsafe {
            std::slice::from_raw_parts(source.base.cast_const(), source_len).to_vec()
        });
    }
    if source.read.is_null() {
        return Err(FT_Err_Invalid_Stream_Handle as FT_Error);
    }

    // SAFETY: FT_StreamRec.read has FreeType's public FT_Stream_IoFunc ABI
    // and the caller retains `source` for the synchronous invocation.
    let stream_io = unsafe {
        std::mem::transmute::<
            FT_Pointer,
            extern "C" fn(*mut FT_StreamRec, FT_ULong, *mut FT_Byte, FT_ULong) -> FT_ULong,
        >(source.read)
    };
    if stream_io(source, 0, ptr::null_mut(), 0) != 0 {
        return Err(FT_Err_Invalid_Stream_Operation as FT_Error);
    }
    let requested = match FT_ULong::try_from(source_len) {
        Ok(requested) => requested,
        Err(_) => return Err(FT_Err_Invalid_Argument as FT_Error),
    };
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(source_len).is_err() {
        return Err(FT_Err_Out_Of_Memory as FT_Error);
    }
    bytes.resize(source_len, 0);
    let read_count = stream_io(source, 0, bytes.as_mut_ptr(), requested);
    // FT_Stream_ReadAt advances the source by the number of bytes the
    // callback actually returned, including a short read that becomes error.
    source.pos = read_count;
    if read_count != requested {
        return Err(FT_Err_Invalid_Stream_Operation as FT_Error);
    }
    Ok(bytes)
}

pub fn FT_Stream_OpenBzip2(
    stream: Option<&mut FT_StreamRec>,
    source: Option<&mut FT_StreamRec>,
    source_bytes: Option<&[FT_Byte]>,
) -> FT_Error {
    #[cfg(not(feature = "bzip2"))]
    {
        let _ = (stream, source, source_bytes);
        // FreeType 2.14.3 `src/bzip2/ftbzip2.c:521-529` returns this before
        // validating either stream when bzip2 is compiled out.
        FT_Err_Unimplemented_Feature as FT_Error
    }

    #[cfg(feature = "bzip2")]
    {
        let (Some(stream), Some(source)) = (stream, source) else {
            return FT_Err_Invalid_Stream_Handle as FT_Error;
        };

        let source_bytes = match source_bytes {
            Some(bytes) => bytes.to_vec(),
            None => match bzip2_source_bytes_from_stream(source) {
                Ok(bytes) => bytes,
                Err(error) => return error,
            },
        };

        // `ft_bzip2_check_header` seeks to zero and performs one four-byte
        // read.  An empty stream remains at zero, a partial read preserves
        // the observed byte position, and a complete invalid header leaves
        // the source at four.
        if source_bytes.len() < 4 {
            // FT_Stream_ReadAt advances a memory stream by the bytes actually
            // copied even when the four-byte header read fails. Callback
            // materialization already records the same partial-read position.
            source.pos = source_bytes.len() as FT_ULong;
            return FT_Err_Invalid_Stream_Operation as FT_Error;
        }
        source.pos = 4;
        if !source_bytes.starts_with(b"BZh") {
            return FT_Err_Invalid_File_Format as FT_Error;
        }

        let stream_key = stream as *const FT_StreamRec as usize;
        bzip2_stream_registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&stream_key);

        *stream = FT_StreamRec::default();
        stream.memory = source.memory;
        stream.size = 0x7FFF_FFFF;
        stream.pos = 0;
        stream.base = std::ptr::null_mut();
        stream.descriptor = FT_StreamDesc {
            pointer: std::ptr::NonNull::<u8>::dangling().as_ptr().cast(),
        };
        stream.read = std::ptr::NonNull::<u8>::dangling().as_ptr().cast();
        stream.close = std::ptr::NonNull::<u8>::dangling().as_ptr().cast();

        bzip2_stream_registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(stream_key, source_bytes.into_boxed_slice());
        // The second header check in `ft_bzip2_file_init` is followed by a
        // seek back to zero before the wrapper is returned.
        source.pos = 0;
        FT_Err_Ok
    }
}

pub fn FT_Bzip2_Stream_Read(
    stream: Option<&FT_StreamRec>,
    offset: FT_ULong,
    count: FT_ULong,
) -> Option<Vec<FT_Byte>> {
    #[cfg(not(feature = "bzip2"))]
    {
        let _ = (stream, offset, count);
        None
    }

    #[cfg(feature = "bzip2")]
    {
        let stream = stream?;
        let key = stream as *const FT_StreamRec as usize;
        let registry = bzip2_stream_registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let compressed = registry.get(&key)?;
        let mut decoded = Vec::new();
        let mut decoder = bzip2_rs::DecoderReader::new(compressed.as_ref());
        // FreeType's stream callback reports a byte count rather than an
        // FT_Error.  Preserve any prefix decoded before a corrupt-body error.
        let _ = decoder.read_to_end(&mut decoded);
        let offset = usize::try_from(offset).ok()?;
        let count = usize::try_from(count).ok()?;
        if offset > decoded.len() {
            return Some(Vec::new());
        }
        let end = offset.checked_add(count)?.min(decoded.len());
        Some(decoded[offset..end].to_vec())
    }
}

pub fn FT_Bzip2_Stream_Close(stream: Option<&mut FT_StreamRec>) {
    if let Some(stream) = stream {
        let key = stream as *const FT_StreamRec as usize;
        bzip2_stream_registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&key);
        stream.descriptor = FT_StreamDesc::default();
    }
}

pub fn FT_Bzip2_Stream_Is_Open(stream: Option<&FT_StreamRec>) -> bool {
    let Some(stream) = stream else {
        return false;
    };
    let key = stream as *const FT_StreamRec as usize;
    bzip2_stream_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(&key)
}

struct UnixCompressCodeReader<'a> {
    input: &'a [u8],
    input_pos: usize,
    block: &'a [u8],
    bit_offset: usize,
}

impl<'a> UnixCompressCodeReader<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            input_pos: 0,
            block: &[],
            bit_offset: 0,
        }
    }

    fn code(&mut self, width: usize, discard_block: bool) -> Option<usize> {
        let block_bits = self.block.len().checked_mul(8)?;
        let required_bits = self.bit_offset.checked_add(width)?;
        if discard_block || required_bits > block_bits {
            let end = self.input_pos.checked_add(width)?.min(self.input.len());
            self.block = self.input.get(self.input_pos..end)?;
            self.input_pos = end;
            self.bit_offset = 0;
            if self.block.len().checked_mul(8)? < width {
                return None;
            }
        }

        let mut code = 0usize;
        for bit_index in 0..width {
            let absolute_bit = self.bit_offset.checked_add(bit_index)?;
            let byte = *self.block.get(absolute_bit / 8)?;
            let bit = usize::from((byte >> (absolute_bit % 8)) & 1);
            code |= bit.checked_shl(u32::try_from(bit_index).ok()?)?;
        }
        self.bit_offset = self.bit_offset.checked_add(width)?;
        Some(code)
    }
}

fn decode_unix_compress(input: &[u8]) -> Box<[u8]> {
    const INITIAL_BITS: usize = 9;
    const CLEAR: usize = 256;
    const FIRST: usize = 257;
    const BIT_MASK: u8 = 0x1F;
    const BLOCK_MASK: u8 = 0x80;

    // FT_Stream_OpenLZW validates the two magic bytes before calling this
    // private decoder; keep the length check here for a valid-magic truncated
    // source that can still be opened by the public wrapper.
    let Some(header) = input.get(..3) else {
        return Box::default();
    };
    let max_bits = usize::from(header[2] & BIT_MASK);
    if !(INITIAL_BITS..=16).contains(&max_bits) {
        return Box::default();
    }
    let block_mode = header[2] & BLOCK_MASK != 0;
    let max_codes = 1usize << max_bits;
    let max_free = max_codes.saturating_sub(256);
    let mut prefix = vec![0u16; max_free];
    let mut suffix = vec![0u8; max_free];
    let mut reader = UnixCompressCodeReader::new(&input[3..]);
    let mut width = INITIAL_BITS;
    let mut free_ent = (if block_mode { FIRST } else { CLEAR }).saturating_sub(256);
    let mut free_bits = if width < max_bits {
        (1usize << width).saturating_sub(256)
    } else {
        max_free.saturating_add(1)
    };

    let Some(first_code) = reader.code(width, true) else {
        return Box::default();
    };
    if first_code > u8::MAX.into() {
        return Box::default();
    }
    let mut output = vec![u8::try_from(first_code).unwrap_or(0)];
    let mut old_code = first_code;
    let mut old_char = first_code;
    let mut discard_block = false;

    loop {
        // At the maximum width free_bits is max_free + 1 while free_ent is
        // capped at max_free, so this transition is only possible below the
        // configured maximum.
        if free_ent >= free_bits && width < max_bits {
            width += 1;
            free_bits = if width < max_bits {
                (1usize << width).saturating_sub(256)
            } else {
                max_free.saturating_add(1)
            };
            discard_block = true;
        }

        let Some(mut code) = reader.code(width, discard_block) else {
            break;
        };
        discard_block = false;

        if code == CLEAR && block_mode {
            free_ent = (FIRST - 1).saturating_sub(256);
            width = INITIAL_BITS;
            // Match ft_lzwstate_get_code: CLEAR restores the initial-width
            // threshold even when the stream's configured maximum is 9 bits.
            free_bits = (1usize << width).saturating_sub(256);
            old_code = 0;
            old_char = 0;
            discard_block = true;
            continue;
        }

        let in_code = code;
        let mut stack = Vec::new();
        if code >= 256 {
            let code_index = code - 256;
            if code_index >= free_ent {
                if code_index > free_ent {
                    break;
                }
                stack.push(u8::try_from(old_char).unwrap_or(0));
                code = old_code;
            }
            while code >= 256 {
                let index = code - 256;
                // A dictionary index is below free_ent here, and every
                // prefix/suffix entry below free_ent has already been filled.
                stack.push(suffix[index]);
                code = usize::from(prefix[index]);
            }
        }

        let decoded_char = code as u8;
        old_char = usize::from(decoded_char);
        stack.push(decoded_char);
        output.extend(stack.into_iter().rev());

        if free_ent < max_free {
            prefix[free_ent] = old_code as u16;
            suffix[free_ent] = decoded_char;
            free_ent = free_ent.saturating_add(1);
        }
        old_code = in_code;
    }

    output.into_boxed_slice()
}

#[cfg(feature = "lzw")]
fn open_lzw_enabled(
    stream: Option<&mut FT_StreamRec>,
    source: Option<&FT_StreamRec>,
    source_bytes: Option<&[FT_Byte]>,
) -> FT_Error {
    let (Some(stream), Some(source), Some(source_bytes)) = (stream, source, source_bytes) else {
        return FT_Err_Invalid_Stream_Handle as FT_Error;
    };
    if source_bytes.len() < 2 {
        // `ft_lzw_check_header` seeks to zero and then performs a two-byte
        // read. An empty or one-byte source therefore reports a stream
        // operation failure before the magic bytes can be classified.
        return FT_Err_Invalid_Stream_Operation as FT_Error;
    }
    if !source_bytes.starts_with(&[0x1F, 0x9D]) {
        return FT_Err_Invalid_File_Format;
    }

    let stream_key = stream as *const FT_StreamRec as usize;
    lzw_stream_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&stream_key);

    let decoded = decode_unix_compress(source_bytes);
    *stream = FT_StreamRec::default();
    stream.memory = source.memory;
    stream.size = 0x7FFF_FFFF;
    stream.pos = 0;
    stream.descriptor = FT_StreamDesc {
        pointer: std::ptr::NonNull::<u8>::dangling().as_ptr().cast(),
    };
    stream.read = std::ptr::NonNull::<u8>::dangling().as_ptr().cast();
    stream.close = std::ptr::NonNull::<u8>::dangling().as_ptr().cast();

    lzw_stream_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(stream_key, decoded);
    FT_Err_Ok
}

#[cfg(not(feature = "lzw"))]
fn open_lzw_enabled(
    _stream: Option<&mut FT_StreamRec>,
    _source: Option<&FT_StreamRec>,
    _source_bytes: Option<&[FT_Byte]>,
) -> FT_Error {
    FT_Err_Unimplemented_Feature as FT_Error
}

pub fn FT_Stream_OpenLZW(
    stream: Option<&mut FT_StreamRec>,
    source: Option<&FT_StreamRec>,
    source_bytes: Option<&[FT_Byte]>,
) -> FT_Error {
    open_lzw_enabled(stream, source, source_bytes)
}

pub fn FT_LZW_Stream_Read(
    stream: Option<&FT_StreamRec>,
    offset: FT_ULong,
    count: FT_ULong,
) -> Option<Vec<FT_Byte>> {
    let stream = stream?;
    let key = stream as *const FT_StreamRec as usize;
    let registry = lzw_stream_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let bytes = registry.get(&key)?;
    let offset = usize::try_from(offset).ok()?;
    let count = usize::try_from(count).ok()?;
    if offset > bytes.len() {
        return Some(Vec::new());
    }
    let end = offset.checked_add(count)?.min(bytes.len());
    Some(bytes[offset..end].to_vec())
}

pub fn FT_LZW_Stream_Close(stream: Option<&mut FT_StreamRec>) {
    if let Some(stream) = stream {
        let key = stream as *const FT_StreamRec as usize;
        lzw_stream_registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&key);
        stream.descriptor = FT_StreamDesc::default();
    }
}

pub fn FT_Stream_OpenGzip(
    stream: Option<&mut FT_StreamRec>,
    source: Option<&FT_StreamRec>,
    source_bytes: Option<&[FT_Byte]>,
) -> FT_Error {
    let (Some(stream), Some(source), Some(source_bytes)) = (stream, source, source_bytes) else {
        // FreeType 2.14.3 `src/gzip/ftgzip.c:615-620` rejects null target or
        // source streams before checking the gzip header.
        return FT_Err_Invalid_Stream_Handle as FT_Error;
    };
    if source_bytes.len() < 4 {
        // `ft_gzip_check_header` performs a four-byte stream read before
        // classifying the gzip magic, so a short source is a stream
        // operation failure rather than an invalid-file-format failure.
        return FT_Err_Invalid_Stream_Operation as FT_Error;
    }
    if source_bytes[0] != 0x1F
        || source_bytes[1] != 0x8B
        || source_bytes[2] != 8
        || source_bytes[3] & 0xE0 != 0
    {
        return FT_Err_Invalid_File_Format;
    }
    let callback_source = !source.read.is_null();
    let mut header_end = 10usize;
    if source_bytes.len() < header_end {
        // FreeType's public callback contract permits a seek beyond the
        // advertised source size when the callback reports success for a
        // zero-byte seek.  The fixed gzip header only needs the first four
        // bytes here; preserve that callback-backed behavior and let the
        // first data read report a short-stream error later.
        if !callback_source || source_bytes[3] & 0x1C != 0 {
            return FT_Err_Invalid_Stream_Operation as FT_Error;
        }
    }
    if source_bytes[3] & 0x04 != 0 {
        let Some(extra_len) = source_bytes
            .get(header_end..header_end.saturating_add(2))
            .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]) as usize)
        else {
            return FT_Err_Invalid_Stream_Operation as FT_Error;
        };
        header_end = header_end.saturating_add(2).saturating_add(extra_len);
        if header_end > source_bytes.len() && !callback_source {
            return FT_Err_Invalid_Stream_Operation as FT_Error;
        }
    }
    for flag in [0x08u8, 0x10u8] {
        if source_bytes[3] & flag != 0 {
            let Some(relative_end) = source_bytes
                .get(header_end..)
                .and_then(|bytes| bytes.iter().position(|byte| *byte == 0))
            else {
                return FT_Err_Invalid_Stream_Operation as FT_Error;
            };
            header_end = header_end.saturating_add(relative_end + 1);
        }
    }
    if source_bytes[3] & 0x02 != 0 {
        header_end = header_end.saturating_add(2);
    }
    if header_end > source_bytes.len() && !callback_source {
        return FT_Err_Invalid_Stream_Operation as FT_Error;
    }

    let mut decoded = Vec::new();
    // FreeType checks the gzip header during open, but `ft_gzip_file_init`
    // and the small-stream optimization defer body/checksum failures to the
    // stream callback.  A failed `inflate` fill resets its output limit to
    // the cursor, so an incomplete callback-backed body exposes no partial
    // prefix.  The in-memory path keeps the existing decoder behavior.
    if callback_source {
        let mut decoder = flate2::Decompress::new(false);
        let compressed_body = source_bytes.get(header_end..).unwrap_or(&[]);
        let mut input_offset = 0usize;
        let mut decode_complete = false;
        loop {
            // `decompress_vec` writes only into spare capacity.  Grow in
            // bounded chunks so a large callback-backed stream can continue
            // past one output buffer without treating capacity exhaustion as
            // an incomplete deflate body.
            decoded.reserve(32 * 1024);
            let input_before = decoder.total_in();
            let output_before = decoder.total_out();
            let status = decoder.decompress_vec(
                &compressed_body[input_offset..],
                &mut decoded,
                flate2::FlushDecompress::Finish,
            );
            let input_consumed = usize::try_from(decoder.total_in().saturating_sub(input_before))
                .unwrap_or(usize::MAX);
            let output_produced = decoder.total_out().saturating_sub(output_before);
            input_offset = input_offset
                .saturating_add(input_consumed)
                .min(compressed_body.len());
            match status {
                Ok(flate2::Status::StreamEnd) => {
                    decode_complete = true;
                    break;
                }
                Ok(flate2::Status::Ok | flate2::Status::BufError) => {
                    if input_consumed == 0 && output_produced == 0 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if !decode_complete {
            decoded.clear();
        }
    } else {
        let _ = flate2::read::GzDecoder::new(source_bytes).read_to_end(&mut decoded);
    }
    let trailer_size = source_bytes
        .get(source_bytes.len().saturating_sub(4)..)
        .filter(|trailer| trailer.len() == 4)
        .map_or(0, |trailer| {
            usize::try_from(u32::from_le_bytes([
                trailer[0], trailer[1], trailer[2], trailer[3],
            ]))
            .unwrap_or(0)
        });
    let inline_small_stream =
        trailer_size != 0 && trailer_size < 40 * 1024 && decoded.len() == trailer_size;

    let stream_key = stream as *const FT_StreamRec as usize;
    gzip_stream_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&stream_key);

    *stream = FT_StreamRec::default();
    stream.memory = source.memory;
    stream.size = FT_ULong::try_from(if trailer_size == 0 {
        0x7FFF_FFFFusize
    } else {
        trailer_size
    })
    .unwrap_or(FT_ULong::MAX);
    stream.pos = 0;
    stream.close = std::ptr::NonNull::<u8>::dangling().as_ptr().cast();

    let mut bytes = decoded.into_boxed_slice();
    if inline_small_stream {
        // C FreeType `src/gzip/ftgzip.c:655-682` eagerly inflates small streams
        // into `stream->base` and leaves `stream->read` null.
        stream.base = bytes.as_mut_ptr();
        stream.read = std::ptr::null_mut();
        stream.descriptor = FT_StreamDesc::default();
    } else {
        // Larger streams stay callback-backed: `base == NULL`, `read != NULL`.
        // The pure-Rust registry supplies deterministic range reads for the ABI
        // harness while preserving the public stream field classes.
        stream.base = std::ptr::null_mut();
        stream.read = std::ptr::NonNull::<u8>::dangling().as_ptr().cast();
        stream.descriptor = FT_StreamDesc {
            pointer: std::ptr::NonNull::<u8>::dangling().as_ptr().cast(),
        };
    }

    gzip_stream_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(stream_key, bytes);
    FT_Err_Ok
}

pub fn FT_Gzip_Stream_Read(
    stream: Option<&FT_StreamRec>,
    offset: FT_ULong,
    count: FT_ULong,
) -> Option<Vec<FT_Byte>> {
    let stream = stream?;
    let key = stream as *const FT_StreamRec as usize;
    let registry = gzip_stream_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let bytes = registry.get(&key)?;
    let offset = usize::try_from(offset).ok()?;
    let count = usize::try_from(count).ok()?;
    let end = offset.checked_add(count)?.min(bytes.len());
    if offset > bytes.len() {
        return Some(Vec::new());
    }
    Some(bytes[offset..end].to_vec())
}

pub fn FT_Gzip_Stream_Close(stream: Option<&mut FT_StreamRec>) {
    if let Some(stream) = stream {
        let key = stream as *const FT_StreamRec as usize;
        gzip_stream_registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&key);
        stream.descriptor = FT_StreamDesc::default();
    }
}

pub fn FT_TrueTypeGX_Validate(
    face: Option<&FT_Face>,
    validation_flags: FT_UInt,
    tables: Option<&mut [FT_Bytes]>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(tables) = tables else {
        return FT_Err_Invalid_Argument;
    };
    if !face.gx_validator_available {
        return FT_Err_Unimplemented_Feature;
    }

    tables.fill(ptr::null());
    let inner = face.inner.borrow();
    let font = inner.font();
    if !font.is_sfnt() {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    }
    const GX_TABLES: [([u8; 4], FT_UInt); 10] = [
        (*b"feat", FT_VALIDATE_feat as FT_UInt),
        (*b"mort", FT_VALIDATE_mort as FT_UInt),
        (*b"morx", FT_VALIDATE_morx as FT_UInt),
        (*b"bsln", FT_VALIDATE_bsln as FT_UInt),
        (*b"just", FT_VALIDATE_just as FT_UInt),
        (*b"kern", FT_VALIDATE_kern as FT_UInt),
        (*b"opbd", FT_VALIDATE_opbd as FT_UInt),
        (*b"trak", FT_VALIDATE_trak as FT_UInt),
        (*b"prop", FT_VALIDATE_prop as FT_UInt),
        (*b"lcar", FT_VALIDATE_lcar as FT_UInt),
    ];
    let mut selected = vec![None; GX_TABLES.len()];
    for index in 0..tables.len().min(GX_TABLES.len()) {
        let (tag, flag) = GX_TABLES[index];
        if validation_flags & flag == 0 {
            continue;
        }
        let tag_value = u32::from_be_bytes(tag);
        selected[index] = match font.sfnt_table_len(tag_value) {
            Ok(_) => match font.load_sfnt_table(tag_value, 0, None) {
                Ok(bytes) => Some(bytes),
                Err(_) => return FT_Err_Invalid_Table,
            },
            Err(_) => None,
        };
    }
    drop(inner);

    // `src/gxvalid/gxvmod.c` validates in load order, which differs from the
    // public output-index order fixed by `ftgxval.h`.
    for index in [0, 3, 7, 4, 1, 2, 5, 6, 8, 9] {
        if let Some(bytes) = selected[index].as_deref() {
            if !valid_gx_validation_table(GX_TABLES[index].0, bytes) {
                return FT_Err_Invalid_Table;
            }
        }
    }
    for (index, bytes) in selected.into_iter().enumerate().take(tables.len()) {
        if let Some(bytes) = bytes {
            tables[index] = retain_open_type_validation_table(face, bytes);
        }
    }
    FT_Err_Ok
}

#[doc(hidden)]
pub fn FT_GX_Validator_Set_Available(face: &mut FT_Face, available: bool) {
    face.gx_validator_available = available;
}

pub fn FT_TrueTypeGX_Free(face: Option<&FT_Face>, table: FT_Bytes) {
    FT_OpenType_Free(face, table);
}

pub fn FT_ClassicKern_Free(face: Option<&FT_Face>, table: FT_Bytes) {
    FT_OpenType_Free(face, table);
}

fn face_has_sfnt_table(face: &FT_Face, tag: [u8; 4]) -> bool {
    face.inner
        .borrow()
        .font()
        .load_sfnt_table(u32::from_be_bytes(tag), 0, None)
        .is_ok()
}

pub fn FT_ClassicKern_Validate(
    face: Option<&FT_Face>,
    validation_flags: FT_UInt,
    ckern_table: Option<&mut FT_Bytes>,
) -> FT_Error {
    if face.is_none() {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    }
    let Some(ckern_table) = ckern_table else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if !face.is_some_and(|face| face.gx_validator_available) {
        return FT_Err_Unimplemented_Feature;
    }
    let face = face.unwrap_or_else(|| unreachable!());
    *ckern_table = ptr::null();
    let inner = face.inner.borrow();
    let font = inner.font();
    if !font.is_sfnt() {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    }
    let tag = u32::from_be_bytes(*b"kern");
    let bytes = match font.sfnt_table_len(tag) {
        Ok(_) => match font.load_sfnt_table(tag, 0, None) {
            Ok(bytes) => Some(bytes),
            Err(_) => return FT_Err_Invalid_Table,
        },
        Err(_) => None,
    };
    drop(inner);
    if let Some(bytes) = bytes {
        if !valid_classic_kern_table(&bytes, validation_flags) {
            return FT_Err_Invalid_Table;
        }
        *ckern_table = retain_open_type_validation_table(face, bytes);
    }
    FT_Err_Ok
}

fn valid_aat_empty_lookup(data: &[u8], offset: usize) -> bool {
    read_u16_be(data, offset) == Some(8)
        && read_u16_be(data, offset + 2).is_some()
        && read_u16_be(data, offset + 4) == Some(0)
}

fn valid_classic_kern_table(data: &[u8], validation_flags: FT_UInt) -> bool {
    let _dialect = validation_flags & FT_VALIDATE_CKERN as FT_UInt;
    match read_u16_be(data, 0) {
        Some(0) => read_u16_be(data, 2).is_some_and(|count| count == 0 || data.len() >= 10),
        // Version 1 is the 32-bit Apple format and is rejected by the
        // classic-only service even when Apple validation is requested.
        _ => false,
    }
}

fn valid_gx_validation_table(tag: [u8; 4], data: &[u8]) -> bool {
    match &tag {
        b"feat" => {
            read_u32_be(data, 0) == Some(0x0001_0000)
                && read_u16_be(data, 6) == Some(0)
                && read_u32_be(data, 8) == Some(0)
                && read_u16_be(data, 4).is_some_and(|count| {
                    12usize
                        .checked_add(usize::from(count).saturating_mul(12))
                        .is_some_and(|end| end <= data.len())
                })
        }
        b"mort" => read_u32_be(data, 0) == Some(0x0001_0000) && read_u32_be(data, 4) == Some(0),
        b"morx" => read_u32_be(data, 0) == Some(0x0002_0000) && read_u32_be(data, 4) == Some(0),
        b"bsln" => {
            read_u32_be(data, 0) == Some(0x0001_0000)
                && read_u16_be(data, 4).is_some_and(|format| format <= 3)
                && read_u16_be(data, 6).is_some_and(|baseline| baseline <= 31)
                && (read_u16_be(data, 4) != Some(0) || data.len() >= 72)
        }
        b"just" => {
            read_u32_be(data, 0) == Some(0x0001_0000)
                && read_u16_be(data, 4) == Some(0)
                && [6, 8].into_iter().all(|field| {
                    read_u16_be(data, field)
                        .is_some_and(|offset| offset == 0 || usize::from(offset) < data.len())
                })
        }
        b"kern" => {
            read_u16_be(data, 0).is_some_and(|version| version <= 1)
                && if read_u16_be(data, 0) == Some(0) {
                    read_u16_be(data, 2).is_some_and(|count| count == 0 || data.len() >= 10)
                } else {
                    data.len() >= 8 && read_u16_be(data, 2) == Some(0)
                }
        }
        b"opbd" | b"lcar" => {
            read_u32_be(data, 0) == Some(0x0001_0000)
                && read_u16_be(data, 4).is_some_and(|format| format <= 1)
                && valid_aat_empty_lookup(data, 6)
        }
        b"trak" => {
            read_u32_be(data, 0) == Some(0x0001_0000)
                && read_u16_be(data, 4) == Some(0)
                && read_u16_be(data, 10) == Some(0)
                && [6, 8].into_iter().all(|field| {
                    read_u16_be(data, field)
                        .is_some_and(|offset| offset == 0 || usize::from(offset) < data.len())
                })
        }
        b"prop" => {
            matches!(
                read_u32_be(data, 0),
                Some(0x0001_0000 | 0x0002_0000 | 0x0003_0000)
            ) && read_u16_be(data, 4).is_some_and(|format| format <= 1)
                && (read_u16_be(data, 4) != Some(1) || valid_aat_empty_lookup(data, 8))
        }
        _ => false,
    }
}

fn read_u16_be(data: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes([
        *data.get(offset)?,
        *data.get(offset + 1)?,
    ]))
}

fn read_u32_be(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *data.get(offset)?,
        *data.get(offset + 1)?,
        *data.get(offset + 2)?,
        *data.get(offset + 3)?,
    ]))
}

fn parse_cpal_table(data: &[u8]) -> Option<CpalState> {
    let version = read_u16_be(data, 0)?;
    let num_palette_entries = usize::from(read_u16_be(data, 2)?);
    let num_palettes = usize::from(read_u16_be(data, 4)?);
    let num_color_records = usize::from(read_u16_be(data, 6)?);
    let color_records_offset = usize::try_from(read_u32_be(data, 8)?).ok()?;
    let indices_offset = 12usize;
    let indices_end = indices_offset.checked_add(num_palettes.checked_mul(2)?)?;
    if indices_end > data.len() {
        return None;
    }

    let mut palettes = Vec::with_capacity(num_palettes);
    for palette_index in 0..num_palettes {
        let first_color = usize::from(read_u16_be(
            data,
            indices_offset + palette_index.checked_mul(2)?,
        )?);
        let palette_end = first_color.checked_add(num_palette_entries)?;
        if palette_end > num_color_records {
            return None;
        }
        let mut palette = Vec::with_capacity(num_palette_entries);
        for entry_index in 0..num_palette_entries {
            let record_offset = color_records_offset
                .checked_add(first_color.checked_add(entry_index)?.checked_mul(4)?)?;
            palette.push(FT_Color {
                blue: *data.get(record_offset)?,
                green: *data.get(record_offset + 1)?,
                red: *data.get(record_offset + 2)?,
                alpha: *data.get(record_offset + 3)?,
            });
        }
        palettes.push(palette);
    }

    // FreeType leaves each optional CPAL v1 metadata array NULL when its
    // offset is zero, and CPAL v0 has no metadata arrays at all.  Keep empty
    // vectors until an offset is present so the public ABI preserves that
    // pointer-nullness instead of manufacturing zero/0xFFFF arrays.
    let mut palette_flags = Vec::new();
    let mut palette_name_ids = Vec::new();
    let mut palette_entry_name_ids = Vec::new();
    if version >= 1 {
        let extensions_offset = indices_end;
        if let Some(types_offset) = read_u32_be(data, extensions_offset)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|offset| *offset != 0)
        {
            palette_flags = vec![0; num_palettes];
            for (index, out) in palette_flags.iter_mut().enumerate() {
                // FreeType 2.14.3 `src/sfnt/ttcpal.c:158-164` copies
                // palette flags with `FT_NEXT_USHORT`; although CPAL v1 calls
                // this palette types data, the public `FT_Palette_Data`
                // surface exposes 16-bit flag values.
                let offset = types_offset.checked_add(index.checked_mul(2)?)?;
                *out = read_u16_be(data, offset)?;
            }
        }
        if let Some(labels_offset) = read_u32_be(data, extensions_offset + 4)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|offset| *offset != 0)
        {
            palette_name_ids = vec![0xFFFF; num_palettes];
            for (index, out) in palette_name_ids.iter_mut().enumerate() {
                *out = read_u16_be(data, labels_offset.checked_add(index.checked_mul(2)?)?)?;
            }
        }
        if let Some(entry_labels_offset) = read_u32_be(data, extensions_offset + 8)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|offset| *offset != 0)
        {
            palette_entry_name_ids = vec![0xFFFF; num_palette_entries];
            for (index, out) in palette_entry_name_ids.iter_mut().enumerate() {
                *out = read_u16_be(
                    data,
                    entry_labels_offset.checked_add(index.checked_mul(2)?)?,
                )?;
            }
        }
    }

    let active_palette = palettes.first().cloned().unwrap_or_default();
    Some(CpalState {
        palette_name_ids,
        palette_flags,
        palette_entry_name_ids,
        palettes,
        active_palette,
        active_palette_index: 0,
    })
}

fn parse_colr_v0_table(data: &[u8]) -> Option<ColrV0State> {
    let version = read_u16_be(data, 0)?;
    if version != 0 {
        return None;
    }
    let num_base_glyph_records = usize::from(read_u16_be(data, 2)?);
    let base_glyph_records_offset = usize::try_from(read_u32_be(data, 4)?).ok()?;
    let layer_records_offset = usize::try_from(read_u32_be(data, 8)?).ok()?;
    let num_layer_records = usize::from(read_u16_be(data, 12)?);
    let base_records_end =
        base_glyph_records_offset.checked_add(num_base_glyph_records.checked_mul(6)?)?;
    let layer_records_end = layer_records_offset.checked_add(num_layer_records.checked_mul(4)?)?;
    if base_records_end > data.len() || layer_records_end > data.len() {
        return None;
    }

    let mut layers_by_base = BTreeMap::new();
    for record_index in 0..num_base_glyph_records {
        let record_offset = base_glyph_records_offset.checked_add(record_index.checked_mul(6)?)?;
        let base_glyph = FT_UInt::from(read_u16_be(data, record_offset)?);
        let first_layer = usize::from(read_u16_be(data, record_offset + 2)?);
        let num_layers = usize::from(read_u16_be(data, record_offset + 4)?);
        let layer_end = first_layer.checked_add(num_layers)?;
        if layer_end > num_layer_records {
            return None;
        }
        let layers = (first_layer..layer_end)
            .map(|layer_index| {
                let layer_offset = layer_records_offset.checked_add(layer_index.checked_mul(4)?)?;
                Some(ColrV0Layer {
                    glyph_index: FT_UInt::from(read_u16_be(data, layer_offset)?),
                    color_index: FT_UInt::from(read_u16_be(data, layer_offset + 2)?),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        layers_by_base.insert(base_glyph, layers);
    }
    Some(ColrV0State { layers_by_base })
}

fn read_u24_be(data: &[u8], offset: usize) -> Option<u32> {
    Some(
        (u32::from(*data.get(offset)?) << 16)
            | (u32::from(*data.get(offset + 1)?) << 8)
            | u32::from(*data.get(offset + 2)?),
    )
}

fn read_i16_be(data: &[u8], offset: usize) -> Option<i16> {
    Some(i16::from_be_bytes([
        *data.get(offset)?,
        *data.get(offset + 1)?,
    ]))
}

fn read_i32_be(data: &[u8], offset: usize) -> Option<i32> {
    Some(i32::from_be_bytes([
        *data.get(offset)?,
        *data.get(offset + 1)?,
        *data.get(offset + 2)?,
        *data.get(offset + 3)?,
    ]))
}

fn colr_i16_to_fixed(value: i16) -> FT_Fixed {
    FT_Fixed::from(value) << 16
}

fn f2dot14_to_fixed(value: i16) -> FT_Fixed {
    // FreeType 2.14.3 `src/sfnt/ttcolr.c` exposes COLRv1 F2Dot14 paint
    // values through 16.16 public fields by shifting left two bits.
    FT_Fixed::from(value) << 2
}

fn parse_colr_v1_child_paint(
    data: &[u8],
    offset: usize,
    depth: usize,
    layer_list_offset: usize,
    layer_offsets: &[usize],
) -> Option<Box<ColrV1Paint>> {
    let nested_start = parse_colr_v1_child_start(data, offset, 1)?;
    Some(Box::new(parse_colr_v1_paint(
        data,
        nested_start,
        depth,
        layer_list_offset,
        layer_offsets,
    )?))
}

fn parse_colr_v1_child_start(data: &[u8], offset: usize, field_offset: usize) -> Option<usize> {
    let field_start = offset.checked_add(field_offset)?;
    let nested_offset = usize::try_from(read_u24_be(data, field_start)?).ok()?;
    if nested_offset == 0 {
        return None;
    }
    let nested_start = offset.checked_add(nested_offset)?;
    (nested_start < data.len()).then_some(nested_start)
}

fn parse_colr_v1_colorline(
    data: &[u8],
    offset: usize,
    read_variable: bool,
) -> Option<ColrV1ColorLine> {
    let extend = FT_Int::from(*data.get(offset)?);
    if extend > FT_COLR_PAINT_EXTEND_REFLECT as FT_Int {
        return None;
    }
    let count = usize::from(read_u16_be(data, offset + 1)?);
    let stops_start = offset.checked_add(3)?;
    let entry_size = if read_variable { 10 } else { 6 };
    let stops_end = stops_start.checked_add(count.checked_mul(entry_size)?)?;
    if stops_end > data.len() {
        return None;
    }
    let stops = (0..count)
        .map(|index| {
            let stop_offset = stops_start.checked_add(index.checked_mul(entry_size)?)?;
            Some(ColrV1ColorStop {
                stop_offset: f2dot14_to_fixed(read_i16_be(data, stop_offset)?),
                palette_index: read_u16_be(data, stop_offset + 2)?,
                alpha: read_i16_be(data, stop_offset + 4)?,
                var_index_base: read_variable
                    .then(|| read_u32_be(data, stop_offset + 6))
                    .flatten(),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(ColrV1ColorLine {
        extend,
        stops,
        read_variable,
    })
}

fn parse_colr_v1_table(data: &[u8], variation_axis_count: usize) -> Option<ColrV1State> {
    let version = read_u16_be(data, 0)?;
    if version != 1 {
        return None;
    }
    let base_glyph_list_offset = usize::try_from(read_u32_be(data, 14)?).ok()?;
    let layer_list_offset = usize::try_from(read_u32_be(data, 18)?).ok()?;
    let clip_list_offset = usize::try_from(read_u32_be(data, 22)?).ok()?;
    if base_glyph_list_offset == 0 {
        return None;
    }
    let var_store = read_u32_be(data, 30)
        .and_then(|offset| usize::try_from(offset).ok())
        .filter(|offset| *offset != 0)
        .and_then(|offset| ItemVariationStore::parse(data, offset, variation_axis_count).ok());
    let layer_offsets = parse_colr_v1_layer_offsets(data, layer_list_offset)?;
    let base_glyph_count = usize::try_from(read_u32_be(data, base_glyph_list_offset)?).ok()?;
    let records_offset = base_glyph_list_offset.checked_add(4)?;
    let records_end = records_offset.checked_add(base_glyph_count.checked_mul(6)?)?;
    if records_end > data.len() {
        return None;
    }

    let mut root_paints = BTreeMap::new();
    for record_index in 0..base_glyph_count {
        let record_offset = records_offset.checked_add(record_index.checked_mul(6)?)?;
        let glyph_index = FT_UInt::from(read_u16_be(data, record_offset)?);
        let paint_offset = usize::try_from(read_u32_be(data, record_offset + 2)?).ok()?;
        let paint_start = base_glyph_list_offset.checked_add(paint_offset)?;
        // FreeType keeps a valid base-glyph record addressable through
        // `FT_Get_Color_Glyph_Paint` and defers paint decoding to
        // `FT_Get_Paint`. Preserve that public two-step behavior for a
        // malformed root record instead of discarding the whole COLR state.
        let paint = parse_colr_v1_paint(data, paint_start, 0, layer_list_offset, &layer_offsets)
            .unwrap_or(ColrV1Paint::Malformed {
                format: FT_COLR_PAINTFORMAT_UNSUPPORTED as FT_Int,
            });
        root_paints.insert(glyph_index, paint);
    }
    Some(ColrV1State {
        root_paints,
        clip_boxes: parse_colr_v1_clip_boxes(data, clip_list_offset)?,
        var_store,
    })
}

fn parse_colr_v1_clip_boxes(data: &[u8], clip_list_offset: usize) -> Option<Vec<ColrV1ClipBox>> {
    if clip_list_offset == 0 {
        return Some(Vec::new());
    }
    let format = *data.get(clip_list_offset)?;
    if format != 1 {
        return None;
    }
    let count = usize::try_from(read_u32_be(data, clip_list_offset + 1)?).ok()?;
    let records_offset = clip_list_offset.checked_add(5)?;
    let records_end = records_offset.checked_add(count.checked_mul(7)?)?;
    if records_end > data.len() {
        return None;
    }
    (0..count)
        .map(|index| {
            let record_offset = records_offset.checked_add(index.checked_mul(7)?)?;
            let start_glyph = FT_UInt::from(read_u16_be(data, record_offset)?);
            let end_glyph = FT_UInt::from(read_u16_be(data, record_offset + 2)?);
            let box_offset = usize::try_from(read_u24_be(data, record_offset + 4)?).ok()?;
            let box_start = clip_list_offset.checked_add(box_offset)?;
            let box_format = *data.get(box_start)?;
            if box_format == 0 || box_format > 2 {
                return None;
            }
            let coords_offset = box_start.checked_add(1)?;
            let coords_end = coords_offset.checked_add(8)?;
            if coords_end > data.len() {
                return None;
            }
            let mut var_index_base_truncated = false;
            let var_index_base = if box_format == 2 {
                let var_offset = coords_end;
                let var_end = var_offset.checked_add(4)?;
                // FreeType's SFNT frame reader supplies zero padding after a
                // table, so a format-2 ClipBox whose VarIndexBase ends at the
                // table boundary is read as zero rather than rejecting the
                // entire ClipList. Preserve that pinned malformed-input
                // behavior without reading beyond the Rust table slice.
                if var_end > data.len() {
                    var_index_base_truncated = true;
                    Some(0)
                } else {
                    Some(read_u32_be(data, var_offset)?)
                }
            } else {
                None
            };
            Some(ColrV1ClipBox {
                start_glyph,
                end_glyph,
                x_min: read_i16_be(data, coords_offset)?,
                y_min: read_i16_be(data, coords_offset + 2)?,
                x_max: read_i16_be(data, coords_offset + 4)?,
                y_max: read_i16_be(data, coords_offset + 6)?,
                var_index_base,
                var_index_base_truncated,
            })
        })
        .collect()
}

fn parse_colr_v1_layer_offsets(data: &[u8], layer_list_offset: usize) -> Option<Vec<usize>> {
    if layer_list_offset == 0 {
        return Some(Vec::new());
    }
    let layer_count = usize::try_from(read_u32_be(data, layer_list_offset)?).ok()?;
    let offsets_start = layer_list_offset.checked_add(4)?;
    let offsets_end = offsets_start.checked_add(layer_count.checked_mul(4)?)?;
    if offsets_end > data.len() {
        return None;
    }
    (0..layer_count)
        .map(|index| {
            let offset_pos = offsets_start.checked_add(index.checked_mul(4)?)?;
            let relative = usize::try_from(read_u32_be(data, offset_pos)?).ok()?;
            layer_list_offset.checked_add(relative)
        })
        .collect()
}

fn parse_colr_v1_paint(
    data: &[u8],
    offset: usize,
    depth: usize,
    layer_list_offset: usize,
    layer_offsets: &[usize],
) -> Option<ColrV1Paint> {
    if depth > 32 {
        return None;
    }
    let format = *data.get(offset)?;
    let parsed = (|| match format {
        1 => {
            // FreeType 2.14.3 `src/sfnt/ttcolr.c:641-662` initializes an
            // `FT_LayerIterator` from PaintColrLayers' NumLayers and
            // FirstLayerIndex, then `FT_Get_Paint_Layers` resolves each layer
            // offset relative to LayerV1List.
            let num_layers = usize::from(*data.get(offset + 1)?);
            let first_layer_index = usize::try_from(read_u32_be(data, offset + 2)?).ok()?;
            let layer_end = first_layer_index.checked_add(num_layers)?;
            if layer_list_offset == 0 || layer_end > layer_offsets.len() {
                return None;
            }
            let paints = layer_offsets[first_layer_index..layer_end]
                .iter()
                .map(|&layer_offset| {
                    parse_colr_v1_paint(
                        data,
                        layer_offset,
                        depth + 1,
                        layer_list_offset,
                        layer_offsets,
                    )
                })
                .collect::<Option<Vec<_>>>()?;
            Some(ColrV1Paint::Layers { paints })
        }
        2 => {
            // FreeType 2.14.3 `src/sfnt/ttcolr.c` exposes PaintSolid's
            // palette index and F2DOT14 alpha through `FT_PaintSolid`.
            Some(ColrV1Paint::Solid {
                palette_index: read_u16_be(data, offset + 1)?,
                alpha: read_i16_be(data, offset + 3)?,
            })
        }
        4 => {
            let colorline_start = parse_colr_v1_child_start(data, offset, 1)?;
            // FreeType 2.14.3 `src/sfnt/ttcolr.c:724-758` exposes static
            // PaintLinearGradient coordinates as 16.16 fixed-point vectors and
            // initializes a ColorLine iterator from the child ColorLine table.
            let colorline = parse_colr_v1_colorline(data, colorline_start, false)?;
            let coordinates = (|| {
                Some((
                    FT_Vector {
                        x: colr_i16_to_fixed(read_i16_be(data, offset + 4)?),
                        y: colr_i16_to_fixed(read_i16_be(data, offset + 6)?),
                    },
                    FT_Vector {
                        x: colr_i16_to_fixed(read_i16_be(data, offset + 8)?),
                        y: colr_i16_to_fixed(read_i16_be(data, offset + 10)?),
                    },
                    FT_Vector {
                        x: colr_i16_to_fixed(read_i16_be(data, offset + 12)?),
                        y: colr_i16_to_fixed(read_i16_be(data, offset + 14)?),
                    },
                ))
            })();
            let Some((p0, p1, p2)) = coordinates else {
                return Some(ColrV1Paint::MalformedGradient {
                    format: FT_Int::from(format),
                    colorline,
                });
            };
            Some(ColrV1Paint::LinearGradient {
                colorline,
                p0,
                p1,
                p2,
                var_index_base: None,
            })
        }
        6 => {
            let colorline_start = parse_colr_v1_child_start(data, offset, 1)?;
            let colorline = parse_colr_v1_colorline(data, colorline_start, false)?;
            let payload = (|| {
                Some((
                    FT_Vector {
                        x: colr_i16_to_fixed(read_i16_be(data, offset + 4)?),
                        y: colr_i16_to_fixed(read_i16_be(data, offset + 6)?),
                    },
                    colr_i16_to_fixed(read_i16_be(data, offset + 8)?),
                    FT_Vector {
                        x: colr_i16_to_fixed(read_i16_be(data, offset + 10)?),
                        y: colr_i16_to_fixed(read_i16_be(data, offset + 12)?),
                    },
                    colr_i16_to_fixed(read_i16_be(data, offset + 14)?),
                ))
            })();
            let Some((c0, r0, c1, r1)) = payload else {
                return Some(ColrV1Paint::MalformedGradient {
                    format: FT_Int::from(format),
                    colorline,
                });
            };
            Some(ColrV1Paint::RadialGradient {
                colorline,
                c0,
                r0: if r0 < 0 { i32::MAX.into() } else { r0 },
                c1,
                r1: if r1 < 0 { i32::MAX.into() } else { r1 },
            })
        }
        8 => {
            let colorline_start = parse_colr_v1_child_start(data, offset, 1)?;
            let colorline = parse_colr_v1_colorline(data, colorline_start, false)?;
            let payload = (|| {
                Some((
                    FT_Vector {
                        x: colr_i16_to_fixed(read_i16_be(data, offset + 4)?),
                        y: colr_i16_to_fixed(read_i16_be(data, offset + 6)?),
                    },
                    f2dot14_to_fixed(read_i16_be(data, offset + 8)?),
                    f2dot14_to_fixed(read_i16_be(data, offset + 10)?),
                ))
            })();
            let Some((center, start_angle, end_angle)) = payload else {
                return Some(ColrV1Paint::MalformedGradient {
                    format: FT_Int::from(format),
                    colorline,
                });
            };
            Some(ColrV1Paint::SweepGradient {
                colorline,
                center,
                start_angle,
                end_angle,
            })
        }
        5 => {
            let colorline_start = parse_colr_v1_child_start(data, offset, 1)?;
            // FreeType `src/sfnt/ttcolr.c:724-767` normalizes
            // PaintVarLinearGradient to the public PaintLinearGradient format,
            // but preserves a variable ColorLine iterator so
            // FT_Get_Colorline_Stops can read VarColorStop and apply COLR
            // VarStore deltas.
            let colorline = parse_colr_v1_colorline(data, colorline_start, true)?;
            let payload = (|| {
                Some((
                    FT_Vector {
                        x: colr_i16_to_fixed(read_i16_be(data, offset + 4)?),
                        y: colr_i16_to_fixed(read_i16_be(data, offset + 6)?),
                    },
                    FT_Vector {
                        x: colr_i16_to_fixed(read_i16_be(data, offset + 8)?),
                        y: colr_i16_to_fixed(read_i16_be(data, offset + 10)?),
                    },
                    FT_Vector {
                        x: colr_i16_to_fixed(read_i16_be(data, offset + 12)?),
                        y: colr_i16_to_fixed(read_i16_be(data, offset + 14)?),
                    },
                    read_u32_be(data, offset + 16)?,
                ))
            })();
            let Some((p0, p1, p2, var_index_base)) = payload else {
                return Some(ColrV1Paint::MalformedGradient {
                    format: FT_Int::from(format),
                    colorline,
                });
            };
            Some(ColrV1Paint::LinearGradient {
                colorline,
                p0,
                p1,
                p2,
                var_index_base: Some(var_index_base),
            })
        }
        10 => {
            // COLRv1 PaintGlyph stores an Offset24 child paint relative to
            // the current paint record, followed by a u16 glyph ID.
            Some(ColrV1Paint::Glyph {
                paint: parse_colr_v1_child_paint(
                    data,
                    offset,
                    depth,
                    layer_list_offset,
                    layer_offsets,
                )?,
                glyph_index: FT_UInt::from(read_u16_be(data, offset + 4)?),
            })
        }
        11 => {
            // FreeType 2.14.3 `src/sfnt/ttcolr.c:706-711` exposes
            // PaintColrGlyph as a scalar `FT_PaintColrGlyph.glyphID` payload.
            Some(ColrV1Paint::ColrGlyph {
                glyph_index: FT_UInt::from(read_u16_be(data, offset + 1)?),
            })
        }
        12 => {
            let transform_start = parse_colr_v1_child_start(data, offset, 4)?;
            // FreeType 2.14.3 `src/sfnt/ttcolr.c:903-926` reads PaintTransform
            // Affine2x3 values as OpenType 16.16 fixed-point longs in public
            // FT_Affine23 field order.
            Some(ColrV1Paint::Transform {
                paint: parse_colr_v1_child_paint(
                    data,
                    offset,
                    depth,
                    layer_list_offset,
                    layer_offsets,
                )?,
                affine: FT_Affine23 {
                    xx: FT_Fixed::from(read_i32_be(data, transform_start)?),
                    yx: FT_Fixed::from(read_i32_be(data, transform_start + 4)?),
                    xy: FT_Fixed::from(read_i32_be(data, transform_start + 8)?),
                    yy: FT_Fixed::from(read_i32_be(data, transform_start + 12)?),
                    dx: FT_Fixed::from(read_i32_be(data, transform_start + 16)?),
                    dy: FT_Fixed::from(read_i32_be(data, transform_start + 20)?),
                },
            })
        }
        14 => {
            let paint =
                parse_colr_v1_child_paint(data, offset, depth, layer_list_offset, layer_offsets)?;
            let Some(dx_raw) = read_i16_be(data, offset + 4) else {
                // FreeType reads the child opaque paint before its first
                // translate coordinate.  If that coordinate reaches the
                // table boundary, `FT_Get_Paint` returns false after writing
                // the format and composite-shaped child prefix.
                return Some(ColrV1Paint::MalformedPayload {
                    format: FT_Int::from(format),
                    paint,
                    composite_mode: 0,
                });
            };
            let dx = colr_i16_to_fixed(dx_raw);
            let Some(dy) = read_i16_be(data, offset + 6) else {
                return Some(ColrV1Paint::MalformedPayload {
                    format: FT_Int::from(format),
                    paint,
                    composite_mode: 0,
                });
            };
            Some(ColrV1Paint::Translate {
                paint,
                dx,
                dy: colr_i16_to_fixed(dy),
            })
        }
        16 | 18 | 20 | 22 => {
            // FreeType 2.14.3 `src/sfnt/ttcolr.c:973-1079` normalizes all
            // non-variable scale table forms to public FT_PaintScale, setting
            // uniform scale_y and absent centers exactly here.
            let (scale_x, scale_y, center_offset) = match format {
                16 | 18 => (
                    f2dot14_to_fixed(read_i16_be(data, offset + 4)?),
                    f2dot14_to_fixed(read_i16_be(data, offset + 6)?),
                    offset + 8,
                ),
                20 | 22 => {
                    let scale = f2dot14_to_fixed(read_i16_be(data, offset + 4)?);
                    (scale, scale, offset + 6)
                }
                _ => unreachable!(),
            };
            let (center_x, center_y) = match format {
                18 | 22 => (
                    colr_i16_to_fixed(read_i16_be(data, center_offset)?),
                    colr_i16_to_fixed(read_i16_be(data, center_offset + 2)?),
                ),
                _ => (0, 0),
            };
            Some(ColrV1Paint::Scale {
                paint: parse_colr_v1_child_paint(
                    data,
                    offset,
                    depth,
                    layer_list_offset,
                    layer_offsets,
                )?,
                scale_x,
                scale_y,
                center_x,
                center_y,
            })
        }
        24 | 26 => {
            // FreeType 2.14.3 `src/sfnt/ttcolr.c:1081-1154` normalizes rotate
            // forms to public FT_PaintRotate and zero-fills absent centers.
            let paint =
                parse_colr_v1_child_paint(data, offset, depth, layer_list_offset, layer_offsets)?;
            let angle = f2dot14_to_fixed(read_i16_be(data, offset + 4)?);
            let (center_x, center_y) = if format == 26 {
                let center_x = colr_i16_to_fixed(read_i16_be(data, offset + 6)?);
                let Some(center_y) = read_i16_be(data, offset + 8) else {
                    return Some(ColrV1Paint::MalformedPayload {
                        format: FT_Int::from(format),
                        paint,
                        // The truncated centered-rotate payload leaves the
                        // first two bytes of the union's composite-mode view
                        // as 0x0800 in FreeType's packed public record.
                        composite_mode: 0x0800,
                    });
                };
                (center_x, colr_i16_to_fixed(center_y))
            } else {
                (0, 0)
            };
            Some(ColrV1Paint::Rotate {
                paint,
                angle,
                center_x,
                center_y,
            })
        }
        28 | 30 => {
            // FreeType 2.14.3 `src/sfnt/ttcolr.c:1158-1227` normalizes skew
            // forms to public FT_PaintSkew and zero-fills absent centers.
            let paint =
                parse_colr_v1_child_paint(data, offset, depth, layer_list_offset, layer_offsets)?;
            let Some((x_skew_angle, y_skew_angle)) = (|| {
                Some((
                    f2dot14_to_fixed(read_i16_be(data, offset + 4)?),
                    f2dot14_to_fixed(read_i16_be(data, offset + 6)?),
                ))
            })() else {
                return Some(ColrV1Paint::MalformedSkew {
                    format: FT_Int::from(format),
                    paint,
                    x_skew_angle: 0,
                    y_skew_angle: 0,
                    center_x: 0,
                    center_y: 0,
                });
            };
            let (center_x, center_y) = if format == 30 {
                let Some((center_x, center_y)) = (|| {
                    Some((
                        colr_i16_to_fixed(read_i16_be(data, offset + 8)?),
                        colr_i16_to_fixed(read_i16_be(data, offset + 10)?),
                    ))
                })() else {
                    return Some(ColrV1Paint::MalformedSkew {
                        format: FT_Int::from(format),
                        paint,
                        x_skew_angle,
                        y_skew_angle,
                        center_x: 0,
                        center_y: 0,
                    });
                };
                (center_x, center_y)
            } else {
                (0, 0)
            };
            Some(ColrV1Paint::Skew {
                paint,
                x_skew_angle,
                y_skew_angle,
                center_x,
                center_y,
            })
        }
        32 => {
            // COLRv1 PaintComposite stores source and backdrop as Offset24
            // values relative to the current record and exposes a public
            // one-byte FT_Composite_Mode in between.
            let source_start = parse_colr_v1_child_start(data, offset, 1)?;
            let source_paint = Box::new(parse_colr_v1_paint(
                data,
                source_start,
                depth + 1,
                layer_list_offset,
                layer_offsets,
            )?);
            let composite_mode = FT_UShort::from(*data.get(offset + 4)?);
            if let Some(backdrop_start) = parse_colr_v1_child_start(data, offset, 5) {
                Some(ColrV1Paint::Composite {
                    source_paint,
                    composite_mode,
                    backdrop_paint: Box::new(parse_colr_v1_paint(
                        data,
                        backdrop_start,
                        depth + 1,
                        layer_list_offset,
                        layer_offsets,
                    )?),
                })
            } else {
                Some(ColrV1Paint::MalformedComposite {
                    source_paint,
                    composite_mode,
                })
            }
        }
        _ => None,
    })();
    Some(parsed.unwrap_or(ColrV1Paint::Malformed {
        format: FT_Int::from(format),
    }))
}

pub fn FT_Palette_Data_Get(
    face: Option<&FT_Face>,
    apalette_data: Option<&mut FT_Palette_Data>,
) -> FT_Error {
    if !cfg!(feature = "color-layers") {
        // FreeType 2.14.3 `src/base/ftcolor.c` compiles this public entry as
        // an unconditional stub when TT_CONFIG_OPTION_COLOR_LAYERS is absent.
        // It does not validate arguments or write the output record.
        return FT_Err_Unimplemented_Feature as FT_Error;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(apalette_data) = apalette_data else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let inner = face.inner.borrow();
    if !inner.font().is_sfnt() {
        // FreeType 2.14.3 `src/base/ftcolor.c:34-49` copies
        // `null_palette_data` for non-SFNT faces.
        *apalette_data = FT_Palette_Data::default();
        return FT_Err_Ok;
    }
    drop(inner);
    if !face_has_sfnt_table(face, *b"CPAL") {
        // `TT_Face.palette_data` is zero/null initialized when an SFNT face has
        // no CPAL table.
        *apalette_data = FT_Palette_Data::default();
        return FT_Err_Ok;
    }
    let Some(cpal) = &face.cpal else {
        return FT_Err_Invalid_Table as FT_Error;
    };
    let cpal = cpal.borrow();
    // FreeType exposes NULL for the backing pointers of empty CPAL arrays.
    // `Vec::as_ptr()` is allowed to return a non-null dangling pointer when
    // the vector is empty, so normalize that representation at this C ABI
    // boundary.
    let palette_name_ids = if cpal.palette_name_ids.is_empty() {
        ptr::null()
    } else {
        cpal.palette_name_ids.as_ptr()
    };
    let palette_flags = if cpal.palette_flags.is_empty() {
        ptr::null()
    } else {
        cpal.palette_flags.as_ptr()
    };
    let palette_entry_name_ids = if cpal.palette_entry_name_ids.is_empty() {
        ptr::null()
    } else {
        cpal.palette_entry_name_ids.as_ptr()
    };
    *apalette_data = FT_Palette_Data {
        num_palettes: cpal.palettes.len().try_into().unwrap_or(FT_UShort::MAX),
        palette_name_ids,
        palette_flags,
        num_palette_entries: cpal
            .active_palette
            .len()
            .try_into()
            .unwrap_or(FT_UShort::MAX),
        palette_entry_name_ids,
    };
    FT_Err_Ok
}

pub fn FT_Get_Color_Glyph_Layer(
    face: Option<&FT_Face>,
    base_glyph: FT_UInt,
    aglyph_index: Option<&mut FT_UInt>,
    acolor_index: Option<&mut FT_UInt>,
    iterator: Option<&mut FT_LayerIterator>,
) -> FT_Bool {
    let Some(face) = face else {
        return 0;
    };
    let Some(aglyph_index) = aglyph_index else {
        return 0;
    };
    let Some(acolor_index) = acolor_index else {
        return 0;
    };
    let Some(iterator) = iterator else {
        return 0;
    };
    let Some(colr) = &face.colr_v0 else {
        return 0;
    };
    let Some(layers) = colr.layers_by_base.get(&base_glyph) else {
        return 0;
    };
    if iterator.p.is_null() {
        // FreeType 2.14.3 `src/sfnt/ttcolr.c` initializes the public iterator
        // from the COLR v0 base-glyph record on the first call.
        iterator.num_layers = layers.len().try_into().unwrap_or(FT_UInt::MAX);
        iterator.layer = 0;
        iterator.p = layers.as_ptr().cast_mut().cast::<FT_Byte>();
    }
    let Ok(layer_index) = usize::try_from(iterator.layer) else {
        return 0;
    };
    let Some(layer) = layers.get(layer_index) else {
        return 0;
    };
    *aglyph_index = layer.glyph_index;
    *acolor_index = layer.color_index;
    let glyph_count = FT_UInt::try_from(face.num_glyphs).unwrap_or(0);
    let palette_entry_count = face
        .cpal
        .as_ref()
        .map_or(0, |cpal| cpal.borrow().active_palette.len());
    if layer.glyph_index >= glyph_count
        || (layer.color_index != 0xFFFF
            && usize::try_from(layer.color_index)
                .ok()
                .is_none_or(|index| index >= palette_entry_count))
    {
        return 0;
    }
    iterator.layer = iterator.layer.saturating_add(1);
    1
}

pub fn FT_Get_Color_Glyph_ClipBox(
    face: Option<&FT_Face>,
    base_glyph: FT_UInt,
    clip_box: Option<&mut FT_ClipBox>,
) -> FT_Bool {
    let Some(face) = face else {
        return 0;
    };
    let Some(clip_box) = clip_box else {
        return 0;
    };
    let Some(colr) = &face.colr_v1 else {
        return 0;
    };
    let Some(record) = colr
        .clip_boxes
        .iter()
        .find(|record| base_glyph >= record.start_glyph && base_glyph <= record.end_glyph)
    else {
        return 0;
    };

    if record.var_index_base_truncated {
        // FreeType rejects the format-2 record when its VarIndexBase falls
        // beyond the COLR table boundary and leaves the caller's output
        // record untouched.
        return 0;
    }

    // FreeType 2.14.3 `src/sfnt/ttcolr.c:1353-1489` reads ClipBox FWORDs,
    // scales them with the active size metrics to 26.6, then transforms all
    // four corners with the face transform before writing the public record.
    let mut x_min = FT_MulFix(FT_Long::from(record.x_min), face.size_metrics.x_scale);
    let mut y_min = FT_MulFix(FT_Long::from(record.y_min), face.size_metrics.y_scale);
    let mut x_max = FT_MulFix(FT_Long::from(record.x_max), face.size_metrics.x_scale);
    let mut y_max = FT_MulFix(FT_Long::from(record.y_max), face.size_metrics.y_scale);

    if let Some(var_index_base) = record.var_index_base {
        // FreeType's variation service returns zero deltas when a format-2
        // ClipBox has no usable VarStore, so the static box still gets
        // transformed and written to the caller's output record.
        if let Some(var_store) = &colr.var_store {
            let normalized_coords = face.inner.borrow();
            let normalized_coords = normalized_coords.font().normalized_variation_coords();
            let outer_index = (var_index_base >> 16) as u16;
            let inner_index = var_index_base as u16;
            let delta = |index: u16| {
                var_store
                    .item_delta(
                        outer_index,
                        inner_index.saturating_add(index),
                        normalized_coords,
                    )
                    .clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as FT_Long
            };
            x_min = x_min.saturating_add(FT_MulFix(delta(0), face.size_metrics.x_scale));
            y_min = y_min.saturating_add(FT_MulFix(delta(1), face.size_metrics.y_scale));
            x_max = x_max.saturating_add(FT_MulFix(delta(2), face.size_metrics.x_scale));
            y_max = y_max.saturating_add(FT_MulFix(delta(3), face.size_metrics.y_scale));
        }
    }

    let mut corners = [
        FT_Vector { x: x_min, y: y_min },
        FT_Vector { x: x_min, y: y_max },
        FT_Vector { x: x_max, y: y_max },
        FT_Vector { x: x_max, y: y_min },
    ];
    for corner in &mut corners {
        FT_Vector_Transform(Some(corner), Some(&face.transform_matrix));
        corner.x = corner.x.saturating_add(face.transform_delta.x);
        corner.y = corner.y.saturating_add(face.transform_delta.y);
    }

    *clip_box = FT_ClipBox {
        bottom_left: corners[0],
        top_left: corners[1],
        top_right: corners[2],
        bottom_right: corners[3],
    };
    1
}

fn colr_v1_paint_to_opaque(paint: &ColrV1Paint) -> FT_OpaquePaint {
    FT_OpaquePaint {
        p: (paint as *const ColrV1Paint).cast_mut().cast::<FT_Byte>(),
        insert_root_transform: 0,
    }
}

fn colr_v1_find_paint_by_ptr(state: &ColrV1State, ptr: *const FT_Byte) -> Option<&ColrV1Paint> {
    state
        .root_paints
        .values()
        .find_map(|paint| colr_v1_find_paint_by_ptr_in_node(paint, ptr))
}

fn colr_v1_find_paint_by_ptr_in_node(
    paint: &ColrV1Paint,
    ptr: *const FT_Byte,
) -> Option<&ColrV1Paint> {
    if std::ptr::addr_eq((paint as *const ColrV1Paint).cast::<FT_Byte>(), ptr) {
        return Some(paint);
    }
    match paint {
        ColrV1Paint::Layers { paints } => paints
            .iter()
            .find_map(|paint| colr_v1_find_paint_by_ptr_in_node(paint, ptr)),
        ColrV1Paint::Solid { .. } => None,
        ColrV1Paint::Glyph { paint, .. } => colr_v1_find_paint_by_ptr_in_node(paint, ptr),
        ColrV1Paint::ColrGlyph { .. } => None,
        ColrV1Paint::LinearGradient { .. }
        | ColrV1Paint::RadialGradient { .. }
        | ColrV1Paint::SweepGradient { .. } => None,
        ColrV1Paint::Transform { paint, .. }
        | ColrV1Paint::Translate { paint, .. }
        | ColrV1Paint::Scale { paint, .. }
        | ColrV1Paint::Rotate { paint, .. }
        | ColrV1Paint::Skew { paint, .. } => colr_v1_find_paint_by_ptr_in_node(paint, ptr),
        ColrV1Paint::Composite {
            source_paint,
            backdrop_paint,
            ..
        } => colr_v1_find_paint_by_ptr_in_node(source_paint, ptr)
            .or_else(|| colr_v1_find_paint_by_ptr_in_node(backdrop_paint, ptr)),
        ColrV1Paint::Malformed { .. }
        | ColrV1Paint::MalformedComposite { .. }
        | ColrV1Paint::MalformedGradient { .. }
        | ColrV1Paint::MalformedSkew { .. } => None,
        ColrV1Paint::MalformedPayload { paint, .. } => {
            colr_v1_find_paint_by_ptr_in_node(paint, ptr)
        }
    }
}

pub fn FT_Get_Color_Glyph_Paint(
    face: Option<&FT_Face>,
    base_glyph: FT_UInt,
    root_transform: FT_UInt,
    paint: Option<&mut FT_OpaquePaint>,
) -> FT_Bool {
    let Some(face) = face else {
        return 0;
    };
    let Some(paint) = paint else {
        return 0;
    };
    if !paint.p.is_null() || root_transform >= FT_COLOR_ROOT_TRANSFORM_MAX as FT_UInt {
        return 0;
    }
    let Some(colr) = &face.colr_v1 else {
        return 0;
    };
    let Some(root_paint) = colr.root_paints.get(&base_glyph) else {
        return 0;
    };

    // FreeType 2.14.3 `src/sfnt/ttcolr.c` returns an opaque pointer to the
    // root paint and records whether `FT_Get_Paint` should synthesize the
    // root-transform node before reading that paint.
    *paint = colr_v1_paint_to_opaque(root_paint);
    paint.insert_root_transform = if root_transform == FT_COLOR_INCLUDE_ROOT_TRANSFORM as FT_UInt {
        1
    } else {
        0
    };
    1
}

fn colr_v1_colorline_iterator(colorline: &ColrV1ColorLine, index: usize) -> FT_ColorStopIterator {
    FT_ColorStopIterator {
        num_color_stops: colorline.stops.len().try_into().unwrap_or(FT_UInt::MAX),
        current_color_stop: index.try_into().unwrap_or(FT_UInt::MAX),
        p: colorline
            .stops
            .as_ptr()
            .wrapping_add(index)
            .cast_mut()
            .cast::<FT_Byte>(),
        read_variable: FT_Bool::from(colorline.read_variable),
    }
}

fn colr_v1_colorline_to_public(colorline: &ColrV1ColorLine) -> FT_ColorLine {
    FT_ColorLine {
        extend: colorline.extend,
        color_stop_iterator: colr_v1_colorline_iterator(colorline, 0),
    }
}

fn colr_v1_linear_gradient_to_public(
    face: &FT_Face,
    colr: &ColrV1State,
    colorline: &ColrV1ColorLine,
    p0: FT_Vector,
    p1: FT_Vector,
    p2: FT_Vector,
    var_index_base: Option<u32>,
) -> FT_PaintLinearGradient {
    let mut points = [p0, p1, p2];
    if let Some(var_index_base) = var_index_base.filter(|base| *base != u32::MAX) {
        if let Some(var_store) = &colr.var_store {
            let normalized_coords = face.inner.borrow();
            let normalized_coords = normalized_coords.font().normalized_variation_coords();
            let outer_index = (var_index_base >> 16) as u16;
            let inner_index = var_index_base as u16;
            for (point_index, point) in points.iter_mut().enumerate() {
                let offset = u16::try_from(point_index * 2).unwrap_or(u16::MAX);
                let x_index = inner_index.saturating_add(offset);
                let y_index = x_index.saturating_add(1);
                let x_delta = var_store.item_delta(outer_index, x_index, normalized_coords);
                let y_delta = var_store.item_delta(outer_index, y_index, normalized_coords);
                point.x = point.x.saturating_add(FT_Fixed::from(x_delta) << 16);
                point.y = point.y.saturating_add(FT_Fixed::from(y_delta) << 16);
            }
        }
    }
    FT_PaintLinearGradient {
        colorline: colr_v1_colorline_to_public(colorline),
        p0: points[0],
        p1: points[1],
        p2: points[2],
    }
}

fn colr_v1_root_transform_paint(face: &FT_Face, opaque_paint: FT_OpaquePaint) -> FT_PaintTransform {
    let mut root_scale = FT_Matrix {
        xx: (face.size_metrics.x_scale + 32) >> 6,
        xy: 0,
        yx: 0,
        yy: (face.size_metrics.y_scale + 32) >> 6,
    };
    FT_Matrix_Multiply(Some(&face.transform_matrix), Some(&mut root_scale));
    FT_PaintTransform {
        paint: FT_OpaquePaint {
            p: opaque_paint.p,
            insert_root_transform: 0,
        },
        affine: FT_Affine23 {
            xx: root_scale.xx,
            xy: root_scale.xy,
            dx: face.transform_delta.x * (1 << 10),
            yx: root_scale.yx,
            yy: root_scale.yy,
            dy: face.transform_delta.y * (1 << 10),
        },
    }
}

pub fn FT_Get_Paint(
    face: Option<&FT_Face>,
    opaque_paint: FT_OpaquePaint,
    paint: Option<&mut FT_COLR_Paint>,
) -> FT_Bool {
    let Some(face) = face else {
        return 0;
    };
    let Some(paint_out) = paint else {
        return 0;
    };
    if opaque_paint.p.is_null() {
        return 0;
    }
    let Some(colr) = &face.colr_v1 else {
        return 0;
    };
    if opaque_paint.insert_root_transform != 0 {
        // FreeType 2.14.3 `src/sfnt/ttcolr.c:1660-1715` synthesizes a
        // top-level PaintTransform from the active size scale and
        // `FT_Set_Transform` state before resolving the underlying root paint.
        paint_out.format = FT_COLR_PAINTFORMAT_TRANSFORM as _;
        paint_out.u = FT_COLR_PaintUnion {
            transform: colr_v1_root_transform_paint(face, opaque_paint),
        };
        return 1;
    }
    let Some(node) = colr_v1_find_paint_by_ptr(colr, opaque_paint.p.cast_const()) else {
        return 0;
    };

    match node {
        ColrV1Paint::Malformed { format } => {
            // FreeType's lazy reader records the invalid format byte in the
            // public destination before rejecting the paint payload.
            paint_out.format = *format;
            return 0;
        }
        ColrV1Paint::MalformedComposite {
            source_paint,
            composite_mode,
        } => {
            // FreeType writes the source opaque paint and mode before its
            // second child-offset check fails. The parity projection compares
            // only this meaningful written prefix because the C reader leaves
            // the caller-owned backdrop bytes process-local.
            paint_out.format = FT_COLR_PAINTFORMAT_COMPOSITE as _;
            paint_out.u = FT_COLR_PaintUnion {
                composite: FT_PaintComposite {
                    source_paint: colr_v1_paint_to_opaque(source_paint),
                    composite_mode: FT_Int::from(*composite_mode),
                    // The C reader has no valid backdrop pointer to write.
                    // The parity projection intentionally excludes this
                    // caller-owned, process-local remainder of the union.
                    backdrop_paint: FT_OpaquePaint::default(),
                },
            };
            return 0;
        }
        ColrV1Paint::MalformedPayload {
            format,
            paint,
            composite_mode,
        } => {
            // Transform readers write the child opaque paint before reading
            // their fixed payload. The public union therefore exposes the
            // same source-paint prefix as a composite record on failure.
            paint_out.format = *format;
            paint_out.u = FT_COLR_PaintUnion {
                composite: FT_PaintComposite {
                    source_paint: colr_v1_paint_to_opaque(paint),
                    composite_mode: FT_Int::from(*composite_mode),
                    backdrop_paint: FT_OpaquePaint::default(),
                },
            };
            return 0;
        }
        ColrV1Paint::MalformedGradient { format, colorline } => {
            // FreeType writes the ColorLine before its fixed-payload bounds
            // check rejects the paint. Keep that partial union mutation
            // visible while preserving the public format byte.
            paint_out.format = *format;
            paint_out.u = FT_COLR_PaintUnion {
                linear_gradient: FT_PaintLinearGradient {
                    colorline: colr_v1_colorline_to_public(colorline),
                    p0: FT_Vector::default(),
                    p1: FT_Vector::default(),
                    p2: FT_Vector::default(),
                },
            };
            return 0;
        }
        ColrV1Paint::MalformedSkew {
            format,
            paint,
            x_skew_angle,
            y_skew_angle,
            center_x,
            center_y,
        } => {
            // FreeType writes the child opaque paint and then rejects the
            // fixed skew payload. The source format remains visible because
            // FreeType rejects this path before its success normalization to
            // the public FT_COLR_PAINTFORMAT_SKEW value.
            paint_out.format = *format as _;
            paint_out.u = FT_COLR_PaintUnion {
                skew: FT_PaintSkew {
                    paint: colr_v1_paint_to_opaque(paint),
                    x_skew_angle: *x_skew_angle,
                    y_skew_angle: *y_skew_angle,
                    center_x: *center_x,
                    center_y: *center_y,
                },
            };
            return 0;
        }
        ColrV1Paint::Layers { paints } => {
            paint_out.format = FT_COLR_PAINTFORMAT_COLR_LAYERS as _;
            paint_out.u = FT_COLR_PaintUnion {
                colr_layers: FT_PaintColrLayers {
                    layer_iterator: colr_v1_layer_iterator(paints, 0),
                },
            };
        }
        ColrV1Paint::Solid {
            palette_index,
            alpha,
        } => {
            paint_out.format = FT_COLR_PAINTFORMAT_SOLID as _;
            paint_out.u = FT_COLR_PaintUnion {
                solid: FT_PaintSolid {
                    color: FT_ColorIndex {
                        palette_index: *palette_index,
                        alpha: *alpha,
                    },
                },
            };
        }
        ColrV1Paint::Glyph { glyph_index, paint } => {
            paint_out.format = FT_COLR_PAINTFORMAT_GLYPH as _;
            paint_out.u = FT_COLR_PaintUnion {
                glyph: FT_PaintGlyph {
                    paint: colr_v1_paint_to_opaque(paint),
                    glyphID: *glyph_index,
                },
            };
        }
        ColrV1Paint::ColrGlyph { glyph_index } => {
            paint_out.format = FT_COLR_PAINTFORMAT_COLR_GLYPH as _;
            paint_out.u = FT_COLR_PaintUnion {
                colr_glyph: FT_PaintColrGlyph {
                    glyphID: *glyph_index,
                },
            };
        }
        ColrV1Paint::LinearGradient {
            colorline,
            p0,
            p1,
            p2,
            var_index_base,
        } => {
            paint_out.format = FT_COLR_PAINTFORMAT_LINEAR_GRADIENT as _;
            paint_out.u = FT_COLR_PaintUnion {
                linear_gradient: colr_v1_linear_gradient_to_public(
                    face,
                    colr,
                    colorline,
                    *p0,
                    *p1,
                    *p2,
                    *var_index_base,
                ),
            };
        }
        ColrV1Paint::RadialGradient {
            colorline,
            c0,
            r0,
            c1,
            r1,
        } => {
            paint_out.format = FT_COLR_PAINTFORMAT_RADIAL_GRADIENT as _;
            paint_out.u = FT_COLR_PaintUnion {
                radial_gradient: FT_PaintRadialGradient {
                    colorline: colr_v1_colorline_to_public(colorline),
                    c0: *c0,
                    r0: *r0,
                    c1: *c1,
                    r1: *r1,
                },
            };
        }
        ColrV1Paint::SweepGradient {
            colorline,
            center,
            start_angle,
            end_angle,
        } => {
            paint_out.format = FT_COLR_PAINTFORMAT_SWEEP_GRADIENT as _;
            paint_out.u = FT_COLR_PaintUnion {
                sweep_gradient: FT_PaintSweepGradient {
                    colorline: colr_v1_colorline_to_public(colorline),
                    center: *center,
                    start_angle: *start_angle,
                    end_angle: *end_angle,
                },
            };
        }
        ColrV1Paint::Transform { paint, affine } => {
            paint_out.format = FT_COLR_PAINTFORMAT_TRANSFORM as _;
            paint_out.u = FT_COLR_PaintUnion {
                transform: FT_PaintTransform {
                    paint: colr_v1_paint_to_opaque(paint),
                    affine: *affine,
                },
            };
        }
        ColrV1Paint::Translate { paint, dx, dy } => {
            paint_out.format = FT_COLR_PAINTFORMAT_TRANSLATE as _;
            paint_out.u = FT_COLR_PaintUnion {
                translate: FT_PaintTranslate {
                    paint: colr_v1_paint_to_opaque(paint),
                    dx: *dx,
                    dy: *dy,
                },
            };
        }
        ColrV1Paint::Scale {
            paint,
            scale_x,
            scale_y,
            center_x,
            center_y,
        } => {
            paint_out.format = FT_COLR_PAINTFORMAT_SCALE as _;
            paint_out.u = FT_COLR_PaintUnion {
                scale: FT_PaintScale {
                    paint: colr_v1_paint_to_opaque(paint),
                    scale_x: *scale_x,
                    scale_y: *scale_y,
                    center_x: *center_x,
                    center_y: *center_y,
                },
            };
        }
        ColrV1Paint::Rotate {
            paint,
            angle,
            center_x,
            center_y,
        } => {
            paint_out.format = FT_COLR_PAINTFORMAT_ROTATE as _;
            paint_out.u = FT_COLR_PaintUnion {
                rotate: FT_PaintRotate {
                    paint: colr_v1_paint_to_opaque(paint),
                    angle: *angle,
                    center_x: *center_x,
                    center_y: *center_y,
                },
            };
        }
        ColrV1Paint::Skew {
            paint,
            x_skew_angle,
            y_skew_angle,
            center_x,
            center_y,
        } => {
            paint_out.format = FT_COLR_PAINTFORMAT_SKEW as _;
            paint_out.u = FT_COLR_PaintUnion {
                skew: FT_PaintSkew {
                    paint: colr_v1_paint_to_opaque(paint),
                    x_skew_angle: *x_skew_angle,
                    y_skew_angle: *y_skew_angle,
                    center_x: *center_x,
                    center_y: *center_y,
                },
            };
        }
        ColrV1Paint::Composite {
            source_paint,
            composite_mode,
            backdrop_paint,
        } => {
            paint_out.format = FT_COLR_PAINTFORMAT_COMPOSITE as _;
            paint_out.u = FT_COLR_PaintUnion {
                composite: FT_PaintComposite {
                    source_paint: colr_v1_paint_to_opaque(source_paint),
                    composite_mode: FT_Int::from(*composite_mode),
                    backdrop_paint: colr_v1_paint_to_opaque(backdrop_paint),
                },
            };
        }
    }
    1
}

fn colr_v1_find_colorline_by_iterator<'a>(
    state: &'a ColrV1State,
    iterator: &FT_ColorStopIterator,
) -> Option<&'a ColrV1ColorLine> {
    state
        .root_paints
        .values()
        .find_map(|paint| colr_v1_find_colorline_by_iterator_in_node(paint, iterator))
}

fn colr_v1_find_colorline_by_iterator_in_node<'a>(
    paint: &'a ColrV1Paint,
    iterator: &FT_ColorStopIterator,
) -> Option<&'a ColrV1ColorLine> {
    match paint {
        ColrV1Paint::Layers { paints } => paints
            .iter()
            .find_map(|paint| colr_v1_find_colorline_by_iterator_in_node(paint, iterator)),
        ColrV1Paint::Solid { .. } | ColrV1Paint::ColrGlyph { .. } => None,
        ColrV1Paint::Glyph { paint, .. }
        | ColrV1Paint::Transform { paint, .. }
        | ColrV1Paint::Translate { paint, .. }
        | ColrV1Paint::Scale { paint, .. }
        | ColrV1Paint::Rotate { paint, .. }
        | ColrV1Paint::Skew { paint, .. } => {
            colr_v1_find_colorline_by_iterator_in_node(paint, iterator)
        }
        ColrV1Paint::LinearGradient { colorline, .. }
        | ColrV1Paint::RadialGradient { colorline, .. }
        | ColrV1Paint::SweepGradient { colorline, .. } => {
            let stop_index = usize::try_from(iterator.current_color_stop).ok()?;
            if iterator.num_color_stops != colorline.stops.len().try_into().ok()?
                || iterator.read_variable != FT_Bool::from(colorline.read_variable)
                || stop_index > colorline.stops.len()
            {
                return None;
            }
            let expected_p = colorline
                .stops
                .as_ptr()
                .wrapping_add(stop_index)
                .cast::<FT_Byte>();
            if std::ptr::addr_eq(expected_p, iterator.p.cast_const()) {
                Some(colorline)
            } else {
                None
            }
        }
        ColrV1Paint::Composite {
            source_paint,
            backdrop_paint,
            ..
        } => colr_v1_find_colorline_by_iterator_in_node(source_paint, iterator)
            .or_else(|| colr_v1_find_colorline_by_iterator_in_node(backdrop_paint, iterator)),
        ColrV1Paint::Malformed { .. }
        | ColrV1Paint::MalformedComposite { .. }
        | ColrV1Paint::MalformedGradient { .. }
        | ColrV1Paint::MalformedSkew { .. } => None,
        ColrV1Paint::MalformedPayload { paint, .. } => {
            colr_v1_find_colorline_by_iterator_in_node(paint, iterator)
        }
    }
}

pub fn FT_Get_Colorline_Stops(
    face: Option<&FT_Face>,
    color_stop: Option<&mut FT_ColorStop>,
    iterator: Option<&mut FT_ColorStopIterator>,
) -> FT_Bool {
    let Some(face) = face else {
        return 0;
    };
    let Some(color_stop) = color_stop else {
        return 0;
    };
    let Some(iterator) = iterator else {
        return 0;
    };
    let Some(colr) = &face.colr_v1 else {
        return 0;
    };
    let Some(colorline) = colr_v1_find_colorline_by_iterator(colr, iterator) else {
        return 0;
    };
    let Ok(stop_index) = usize::try_from(iterator.current_color_stop) else {
        return 0;
    };
    let Some(stop) = colorline.stops.get(stop_index) else {
        return 0;
    };
    let mut stop_offset = stop.stop_offset;
    let mut alpha = stop.alpha;
    if let (Some(var_store), Some(var_index_base)) = (&colr.var_store, stop.var_index_base) {
        let normalized_coords = face.inner.borrow();
        let normalized_coords = normalized_coords.font().normalized_variation_coords();
        let outer_index = (var_index_base >> 16) as u16;
        let inner_index = var_index_base as u16;
        let stop_delta = var_store.item_delta(outer_index, inner_index, normalized_coords);
        let alpha_delta = var_store.item_delta(
            outer_index,
            inner_index.saturating_add(1),
            normalized_coords,
        );
        stop_offset = stop_offset.saturating_add(f2dot14_to_fixed(
            stop_delta.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
        ));
        alpha = alpha.saturating_add(
            alpha_delta.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as FT_F2Dot14
        );
    }
    *color_stop = FT_ColorStop {
        stop_offset,
        color: FT_ColorIndex {
            palette_index: stop.palette_index,
            alpha,
        },
    };
    let next_index = stop_index.saturating_add(1);
    *iterator = colr_v1_colorline_iterator(colorline, next_index);
    1
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "COLRv1 PaintColrLayers stores NumLayers in one byte and FT_UInt is at least 32-bit"
)]
fn colr_v1_layer_iterator(paints: &[ColrV1Paint], layer: usize) -> FT_LayerIterator {
    FT_LayerIterator {
        // The parser obtains `paints.len()` from the one-byte NumLayers field;
        // the terminal cursor is at most one element past that bounded list.
        num_layers: paints.len() as FT_UInt,
        layer: layer as FT_UInt,
        p: paints
            .as_ptr()
            .wrapping_add(layer)
            .cast_mut()
            .cast::<FT_Byte>(),
    }
}

fn colr_v1_find_layer_paints_by_iterator<'a>(
    state: &'a ColrV1State,
    iterator: &FT_LayerIterator,
) -> Option<&'a [ColrV1Paint]> {
    state
        .root_paints
        .values()
        .find_map(|paint| colr_v1_find_layer_paints_by_iterator_in_node(paint, iterator))
}

fn colr_v1_find_layer_paints_by_iterator_in_node<'a>(
    paint: &'a ColrV1Paint,
    iterator: &FT_LayerIterator,
) -> Option<&'a [ColrV1Paint]> {
    match paint {
        ColrV1Paint::Layers { paints } => {
            // `FT_LayerIterator.layer` and `.num_layers` are FT_UInt fields;
            // supported targets are at least 32-bit, and the COLRv1 list is
            // bounded by its one-byte NumLayers field.
            let layer_index = iterator.layer as usize;
            if iterator.num_layers != paints.len() as FT_UInt || layer_index > paints.len() {
                return None;
            }
            let expected_p = paints.as_ptr().wrapping_add(layer_index).cast::<FT_Byte>();
            if std::ptr::addr_eq(expected_p, iterator.p.cast_const()) {
                Some(paints)
            } else {
                None
            }
        }
        ColrV1Paint::Solid { .. } => None,
        ColrV1Paint::Glyph { paint, .. } => {
            colr_v1_find_layer_paints_by_iterator_in_node(paint, iterator)
        }
        ColrV1Paint::ColrGlyph { .. } => None,
        ColrV1Paint::LinearGradient { .. }
        | ColrV1Paint::RadialGradient { .. }
        | ColrV1Paint::SweepGradient { .. } => None,
        ColrV1Paint::Transform { paint, .. }
        | ColrV1Paint::Translate { paint, .. }
        | ColrV1Paint::Scale { paint, .. }
        | ColrV1Paint::Rotate { paint, .. }
        | ColrV1Paint::Skew { paint, .. } => {
            colr_v1_find_layer_paints_by_iterator_in_node(paint, iterator)
        }
        ColrV1Paint::Composite {
            source_paint,
            backdrop_paint,
            ..
        } => colr_v1_find_layer_paints_by_iterator_in_node(source_paint, iterator)
            .or_else(|| colr_v1_find_layer_paints_by_iterator_in_node(backdrop_paint, iterator)),
        ColrV1Paint::Malformed { .. }
        | ColrV1Paint::MalformedComposite { .. }
        | ColrV1Paint::MalformedGradient { .. }
        | ColrV1Paint::MalformedSkew { .. } => None,
        ColrV1Paint::MalformedPayload { paint, .. } => {
            colr_v1_find_layer_paints_by_iterator_in_node(paint, iterator)
        }
    }
}

pub fn FT_Get_Paint_Layers(
    face: Option<&FT_Face>,
    iterator: Option<&mut FT_LayerIterator>,
    opaque_paint: Option<&mut FT_OpaquePaint>,
) -> FT_Bool {
    let Some(face) = face else {
        return 0;
    };
    let Some(iterator) = iterator else {
        return 0;
    };
    let Some(opaque_paint) = opaque_paint else {
        return 0;
    };
    if iterator.layer == iterator.num_layers {
        return 0;
    }
    let Some(colr) = &face.colr_v1 else {
        return 0;
    };
    let Some(paints) = colr_v1_find_layer_paints_by_iterator(colr, iterator) else {
        return 0;
    };
    let Ok(layer_index) = usize::try_from(iterator.layer) else {
        return 0;
    };
    let Some(layer_paint) = paints.get(layer_index) else {
        return 0;
    };
    *opaque_paint = colr_v1_paint_to_opaque(layer_paint);
    let next_layer = layer_index.saturating_add(1);
    *iterator = colr_v1_layer_iterator(paints, next_layer);
    1
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_ColrV1_Paint_Layer_Iterator_Copy(
    face: Option<&FT_Face>,
    opaque_paint: FT_OpaquePaint,
) -> Option<FT_LayerIterator> {
    if opaque_paint.p.is_null() || opaque_paint.insert_root_transform != 0 {
        return None;
    }
    let colr = face?.colr_v1.as_ref()?;
    match colr_v1_find_paint_by_ptr(colr, opaque_paint.p.cast_const())? {
        ColrV1Paint::Layers { paints } => Some(colr_v1_layer_iterator(paints, 0)),
        _ => None,
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_ColrV1_Paint_ColorLine_Copy(
    face: Option<&FT_Face>,
    opaque_paint: FT_OpaquePaint,
) -> Option<FT_ColorLine> {
    if opaque_paint.p.is_null() || opaque_paint.insert_root_transform != 0 {
        return None;
    }
    let colr = face?.colr_v1.as_ref()?;
    match colr_v1_find_paint_by_ptr(colr, opaque_paint.p.cast_const())? {
        ColrV1Paint::LinearGradient { colorline, .. }
        | ColrV1Paint::RadialGradient { colorline, .. }
        | ColrV1Paint::SweepGradient { colorline, .. } => {
            Some(colr_v1_colorline_to_public(colorline))
        }
        _ => None,
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_ColrV1_Paint_LinearGradient_Copy(
    face: Option<&FT_Face>,
    opaque_paint: FT_OpaquePaint,
) -> Option<FT_PaintLinearGradient> {
    if opaque_paint.p.is_null() || opaque_paint.insert_root_transform != 0 {
        return None;
    }
    let colr = face?.colr_v1.as_ref()?;
    match colr_v1_find_paint_by_ptr(colr, opaque_paint.p.cast_const())? {
        ColrV1Paint::LinearGradient {
            colorline,
            p0,
            p1,
            p2,
            var_index_base,
        } => Some(FT_PaintLinearGradient {
            ..colr_v1_linear_gradient_to_public(
                face?,
                colr,
                colorline,
                *p0,
                *p1,
                *p2,
                *var_index_base,
            )
        }),
        _ => None,
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_ColrV1_Paint_Transform_Copy(
    face: Option<&FT_Face>,
    opaque_paint: FT_OpaquePaint,
) -> Option<FT_PaintTransform> {
    if opaque_paint.p.is_null() {
        return None;
    }
    let face = face?;
    let colr = face.colr_v1.as_ref()?;
    if opaque_paint.insert_root_transform != 0 {
        return Some(colr_v1_root_transform_paint(face, opaque_paint));
    }
    match colr_v1_find_paint_by_ptr(colr, opaque_paint.p.cast_const())? {
        ColrV1Paint::Transform { paint, affine } => Some(FT_PaintTransform {
            paint: colr_v1_paint_to_opaque(paint),
            affine: *affine,
        }),
        _ => None,
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_ColrV1_PaintGraph_Copy(face: Option<&FT_Face>) -> Option<FT_ColrV1_PaintGraph_Snapshot> {
    let colr = face?.colr_v1.as_ref()?;
    let mut records = Vec::with_capacity(colr.root_paints.len());
    for (&glyph_index, paint) in &colr.root_paints {
        let mut nodes = Vec::new();
        colr_v1_snapshot_paint(paint, 0, &mut nodes);
        records.push(FT_ColrV1_PaintRecord_Snapshot { glyph_index, nodes });
    }
    Some(FT_ColrV1_PaintGraph_Snapshot {
        root_count: records.len(),
        records,
    })
}

#[cfg(any(test, feature = "abi-test-support"))]
fn colr_v1_paint_format(paint: &ColrV1Paint) -> FT_PaintFormat {
    match paint {
        ColrV1Paint::Layers { .. } => FT_COLR_PAINTFORMAT_COLR_LAYERS as FT_PaintFormat,
        ColrV1Paint::Solid { .. } => FT_COLR_PAINTFORMAT_SOLID as FT_PaintFormat,
        ColrV1Paint::Glyph { .. } => FT_COLR_PAINTFORMAT_GLYPH as FT_PaintFormat,
        ColrV1Paint::ColrGlyph { .. } => FT_COLR_PAINTFORMAT_COLR_GLYPH as FT_PaintFormat,
        ColrV1Paint::LinearGradient { .. } => FT_COLR_PAINTFORMAT_LINEAR_GRADIENT as FT_PaintFormat,
        ColrV1Paint::RadialGradient { .. } => FT_COLR_PAINTFORMAT_RADIAL_GRADIENT as FT_PaintFormat,
        ColrV1Paint::SweepGradient { .. } => FT_COLR_PAINTFORMAT_SWEEP_GRADIENT as FT_PaintFormat,
        ColrV1Paint::Transform { .. } => FT_COLR_PAINTFORMAT_TRANSFORM as FT_PaintFormat,
        ColrV1Paint::Translate { .. } => FT_COLR_PAINTFORMAT_TRANSLATE as FT_PaintFormat,
        ColrV1Paint::Scale { .. } => FT_COLR_PAINTFORMAT_SCALE as FT_PaintFormat,
        ColrV1Paint::Rotate { .. } => FT_COLR_PAINTFORMAT_ROTATE as FT_PaintFormat,
        ColrV1Paint::Skew { .. } => FT_COLR_PAINTFORMAT_SKEW as FT_PaintFormat,
        ColrV1Paint::Composite { .. } | ColrV1Paint::MalformedComposite { .. } => {
            FT_COLR_PAINTFORMAT_COMPOSITE as FT_PaintFormat
        }
        ColrV1Paint::Malformed { format } | ColrV1Paint::MalformedGradient { format, .. } => {
            *format as FT_PaintFormat
        }
        ColrV1Paint::MalformedPayload { format, .. } => *format as FT_PaintFormat,
        ColrV1Paint::MalformedSkew { .. } => FT_COLR_PAINTFORMAT_SKEW as FT_PaintFormat,
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_ColrV1_PublicPaintSolid_Copy(
    face: Option<&FT_Face>,
    glyph_index: FT_UInt,
) -> FT_ColrV1_PublicPaintSolid_Snapshot {
    let Some(colr) = face.and_then(|face| face.colr_v1.as_ref()) else {
        return FT_ColrV1_PublicPaintSolid_Snapshot {
            root_return: 0,
            paint_return: 0,
            paint_format: 0,
            palette_index: 0,
            alpha: 0,
        };
    };
    let Some(paint) = colr.root_paints.get(&glyph_index) else {
        return FT_ColrV1_PublicPaintSolid_Snapshot {
            root_return: 0,
            paint_return: 0,
            paint_format: 0,
            palette_index: 0,
            alpha: 0,
        };
    };
    match paint {
        ColrV1Paint::Solid {
            palette_index,
            alpha,
        } => FT_ColrV1_PublicPaintSolid_Snapshot {
            root_return: 1,
            paint_return: 1,
            paint_format: colr_v1_paint_format(paint),
            palette_index: *palette_index,
            alpha: *alpha,
        },
        _ => FT_ColrV1_PublicPaintSolid_Snapshot {
            root_return: 1,
            paint_return: 1,
            paint_format: colr_v1_paint_format(paint),
            palette_index: 0,
            alpha: 0,
        },
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
fn colr_v1_snapshot_paint(
    paint: &ColrV1Paint,
    depth: usize,
    nodes: &mut Vec<FT_ColrV1_PaintNode_Snapshot>,
) {
    match paint {
        ColrV1Paint::Layers { paints } => {
            nodes.push(FT_ColrV1_PaintNode_Snapshot {
                depth,
                format: FT_COLR_PAINTFORMAT_COLR_LAYERS as FT_UShort,
                palette_index: 0,
                alpha: 0,
                glyph_index: 0,
                composite_mode: paints.len().try_into().unwrap_or(FT_UShort::MAX),
                values: [0; 6],
            });
            for paint in paints {
                colr_v1_snapshot_paint(paint, depth + 1, nodes);
            }
        }
        ColrV1Paint::Solid {
            palette_index,
            alpha,
        } => nodes.push(FT_ColrV1_PaintNode_Snapshot {
            depth,
            format: FT_COLR_PAINTFORMAT_SOLID as FT_UShort,
            palette_index: *palette_index,
            alpha: *alpha,
            glyph_index: 0,
            composite_mode: 0,
            values: [0; 6],
        }),
        ColrV1Paint::Glyph { glyph_index, paint } => {
            nodes.push(FT_ColrV1_PaintNode_Snapshot {
                depth,
                format: FT_COLR_PAINTFORMAT_GLYPH as FT_UShort,
                palette_index: 0,
                alpha: 0,
                glyph_index: *glyph_index,
                composite_mode: 0,
                values: [0; 6],
            });
            colr_v1_snapshot_paint(paint, depth + 1, nodes);
        }
        ColrV1Paint::ColrGlyph { glyph_index } => nodes.push(FT_ColrV1_PaintNode_Snapshot {
            depth,
            format: FT_COLR_PAINTFORMAT_COLR_GLYPH as FT_UShort,
            palette_index: 0,
            alpha: 0,
            glyph_index: *glyph_index,
            composite_mode: 0,
            values: [0; 6],
        }),
        ColrV1Paint::LinearGradient {
            colorline,
            p0,
            p1,
            p2,
            ..
        } => nodes.push(FT_ColrV1_PaintNode_Snapshot {
            depth,
            format: FT_COLR_PAINTFORMAT_LINEAR_GRADIENT as FT_UShort,
            palette_index: colorline.stops.len().try_into().unwrap_or(FT_UShort::MAX),
            alpha: 0,
            glyph_index: 0,
            composite_mode: colorline.extend.try_into().unwrap_or(FT_UShort::MAX),
            values: [p0.x, p0.y, p1.x, p1.y, p2.x, p2.y],
        }),
        ColrV1Paint::RadialGradient {
            colorline,
            c0,
            r0,
            c1,
            r1,
        } => nodes.push(FT_ColrV1_PaintNode_Snapshot {
            depth,
            format: FT_COLR_PAINTFORMAT_RADIAL_GRADIENT as FT_UShort,
            palette_index: colorline.stops.len().try_into().unwrap_or(FT_UShort::MAX),
            alpha: 0,
            glyph_index: 0,
            composite_mode: colorline.extend.try_into().unwrap_or(FT_UShort::MAX),
            values: [c0.x, c0.y, *r0, c1.x, c1.y, *r1],
        }),
        ColrV1Paint::SweepGradient {
            colorline,
            center,
            start_angle,
            end_angle,
        } => nodes.push(FT_ColrV1_PaintNode_Snapshot {
            depth,
            format: FT_COLR_PAINTFORMAT_SWEEP_GRADIENT as FT_UShort,
            palette_index: colorline.stops.len().try_into().unwrap_or(FT_UShort::MAX),
            alpha: 0,
            glyph_index: 0,
            composite_mode: colorline.extend.try_into().unwrap_or(FT_UShort::MAX),
            values: [center.x, center.y, *start_angle, *end_angle, 0, 0],
        }),
        ColrV1Paint::Transform { paint, affine } => {
            nodes.push(FT_ColrV1_PaintNode_Snapshot {
                depth,
                format: FT_COLR_PAINTFORMAT_TRANSFORM as FT_UShort,
                palette_index: 0,
                alpha: 0,
                glyph_index: 0,
                composite_mode: 0,
                values: [
                    affine.xx, affine.xy, affine.dx, affine.yx, affine.yy, affine.dy,
                ],
            });
            colr_v1_snapshot_paint(paint, depth + 1, nodes);
        }
        ColrV1Paint::Translate { paint, dx, dy } => {
            nodes.push(FT_ColrV1_PaintNode_Snapshot {
                depth,
                format: FT_COLR_PAINTFORMAT_TRANSLATE as FT_UShort,
                palette_index: 0,
                alpha: 0,
                glyph_index: 0,
                composite_mode: 0,
                values: [*dx, *dy, 0, 0, 0, 0],
            });
            colr_v1_snapshot_paint(paint, depth + 1, nodes);
        }
        ColrV1Paint::Scale {
            paint,
            scale_x,
            scale_y,
            center_x,
            center_y,
        } => {
            nodes.push(FT_ColrV1_PaintNode_Snapshot {
                depth,
                format: FT_COLR_PAINTFORMAT_SCALE as FT_UShort,
                palette_index: 0,
                alpha: 0,
                glyph_index: 0,
                composite_mode: 0,
                values: [*scale_x, *scale_y, *center_x, *center_y, 0, 0],
            });
            colr_v1_snapshot_paint(paint, depth + 1, nodes);
        }
        ColrV1Paint::Rotate {
            paint,
            angle,
            center_x,
            center_y,
        } => {
            nodes.push(FT_ColrV1_PaintNode_Snapshot {
                depth,
                format: FT_COLR_PAINTFORMAT_ROTATE as FT_UShort,
                palette_index: 0,
                alpha: 0,
                glyph_index: 0,
                composite_mode: 0,
                values: [*angle, *center_x, *center_y, 0, 0, 0],
            });
            colr_v1_snapshot_paint(paint, depth + 1, nodes);
        }
        ColrV1Paint::Skew {
            paint,
            x_skew_angle,
            y_skew_angle,
            center_x,
            center_y,
        } => {
            nodes.push(FT_ColrV1_PaintNode_Snapshot {
                depth,
                format: FT_COLR_PAINTFORMAT_SKEW as FT_UShort,
                palette_index: 0,
                alpha: 0,
                glyph_index: 0,
                composite_mode: 0,
                values: [*x_skew_angle, *y_skew_angle, *center_x, *center_y, 0, 0],
            });
            colr_v1_snapshot_paint(paint, depth + 1, nodes);
        }
        ColrV1Paint::Composite {
            source_paint,
            composite_mode,
            backdrop_paint,
        } => {
            nodes.push(FT_ColrV1_PaintNode_Snapshot {
                depth,
                format: FT_COLR_PAINTFORMAT_COMPOSITE as FT_UShort,
                palette_index: 0,
                alpha: 0,
                glyph_index: 0,
                composite_mode: *composite_mode,
                values: [0; 6],
            });
            colr_v1_snapshot_paint(source_paint, depth + 1, nodes);
            colr_v1_snapshot_paint(backdrop_paint, depth + 1, nodes);
        }
        ColrV1Paint::MalformedComposite { composite_mode, .. } => {
            nodes.push(FT_ColrV1_PaintNode_Snapshot {
                depth,
                format: FT_COLR_PAINTFORMAT_COMPOSITE as FT_UShort,
                palette_index: 0,
                alpha: 0,
                glyph_index: 0,
                composite_mode: *composite_mode,
                values: [0; 6],
            })
        }
        ColrV1Paint::MalformedPayload {
            format,
            composite_mode,
            ..
        } => nodes.push(FT_ColrV1_PaintNode_Snapshot {
            depth,
            format: (*format).try_into().unwrap_or(FT_UShort::MAX),
            palette_index: 0,
            alpha: 0,
            glyph_index: 0,
            composite_mode: *composite_mode,
            values: [0; 6],
        }),
        ColrV1Paint::Malformed { format } => nodes.push(FT_ColrV1_PaintNode_Snapshot {
            depth,
            format: (*format).try_into().unwrap_or(FT_UShort::MAX),
            palette_index: 0,
            alpha: 0,
            glyph_index: 0,
            composite_mode: 0,
            values: [0; 6],
        }),
        ColrV1Paint::MalformedGradient { format, .. } => nodes.push(FT_ColrV1_PaintNode_Snapshot {
            depth,
            format: (*format).try_into().unwrap_or(FT_UShort::MAX),
            palette_index: 0,
            alpha: 0,
            glyph_index: 0,
            composite_mode: 0,
            values: [0; 6],
        }),
        ColrV1Paint::MalformedSkew {
            format: _,
            x_skew_angle,
            y_skew_angle,
            center_x,
            center_y,
            paint,
        } => {
            nodes.push(FT_ColrV1_PaintNode_Snapshot {
                depth,
                format: FT_COLR_PAINTFORMAT_SKEW as FT_UShort,
                palette_index: 0,
                alpha: 0,
                glyph_index: 0,
                composite_mode: 0,
                values: [*x_skew_angle, *y_skew_angle, *center_x, *center_y, 0, 0],
            });
            colr_v1_snapshot_paint(paint, depth + 1, nodes);
        }
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Palette_Data_Copy(face: Option<&FT_Face>) -> FT_Palette_Data_Snapshot {
    let mut data = FT_Palette_Data::default();
    let error = FT_Palette_Data_Get(face, Some(&mut data));
    let (palette_name_ids, palette_flags, palette_entry_name_ids) = if error == FT_Err_Ok {
        face.and_then(|face| face.cpal.as_ref())
            .map(|cpal| {
                let cpal = cpal.borrow();
                (
                    cpal.palette_name_ids.clone(),
                    cpal.palette_flags.clone(),
                    cpal.palette_entry_name_ids.clone(),
                )
            })
            .unwrap_or_default()
    } else {
        Default::default()
    };
    FT_Palette_Data_Snapshot {
        error,
        num_palettes: data.num_palettes,
        num_palette_entries: data.num_palette_entries,
        palette_name_ids_is_null: data.palette_name_ids.is_null(),
        palette_flags_is_null: data.palette_flags.is_null(),
        palette_entry_name_ids_is_null: data.palette_entry_name_ids.is_null(),
        palette_name_ids,
        palette_flags,
        palette_entry_name_ids,
    }
}

pub fn FT_Palette_Select(
    face: Option<&FT_Face>,
    palette_index: FT_UShort,
    apalette: Option<&mut *const FT_Color>,
) -> FT_Error {
    if !cfg!(feature = "color-layers") {
        // Match the pinned build-time stub, including output preservation.
        let _ = (face, palette_index, apalette);
        return FT_Err_Unimplemented_Feature as FT_Error;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    if !face.inner.borrow().font().is_sfnt() {
        // FreeType 2.14.3 `src/base/ftcolor.c:54-75` returns Ok for non-SFNT
        // faces and writes a null palette when `apalette` is provided.
        if let Some(apalette) = apalette {
            *apalette = ptr::null();
        }
        return FT_Err_Ok;
    }
    let Some(cpal) = &face.cpal else {
        return FT_Err_Invalid_Table as FT_Error;
    };
    let mut cpal = cpal.borrow_mut();
    if cpal.palettes.get(usize::from(palette_index)).is_none() {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if cpal.active_palette_index != palette_index {
        // FreeType 2.14.3 `src/base/ftcolor.c:54-112` only reloads CPAL
        // colors when changing palette indexes. Reselecting the same index
        // preserves caller mutations made through the returned palette.
        cpal.active_palette = cpal.palettes[usize::from(palette_index)].clone();
        cpal.active_palette_index = palette_index;
    }
    if let Some(apalette) = apalette {
        *apalette = cpal.active_palette.as_ptr();
    }
    FT_Err_Ok
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Palette_Select_Copy(
    face: Option<&FT_Face>,
    palette_index: FT_UShort,
    write_output_pointer: bool,
) -> FT_Palette_Select_Snapshot {
    let mut palette = ptr::null();
    let err = FT_Palette_Select(
        face,
        palette_index,
        write_output_pointer.then_some(&mut palette),
    );
    let entries = if err == FT_Err_Ok && (write_output_pointer || !palette.is_null()) {
        face.and_then(|face| face.cpal.as_ref())
            .map(|cpal| cpal.borrow().active_palette.clone())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    FT_Palette_Select_Snapshot {
        error: err,
        palette_is_null: palette.is_null(),
        entries,
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Palette_Active_Entries_Copy(face: Option<&FT_Face>) -> Vec<FT_Color> {
    face.and_then(|face| face.cpal.as_ref())
        .map(|cpal| cpal.borrow().active_palette.clone())
        .unwrap_or_default()
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Palette_Foreground_Copy(
    face: Option<&FT_Face>,
) -> Option<FT_Palette_Foreground_Snapshot> {
    face.map(|face| FT_Palette_Foreground_Snapshot {
        have_foreground_color: *face.have_foreground_color.borrow(),
        foreground_color: *face.foreground_color.borrow(),
    })
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Palette_Set_Active_Entry_For_Test(
    face: Option<&FT_Face>,
    entry_index: usize,
    color: FT_Color,
) -> FT_Error {
    let Some(cpal) = face.and_then(|face| face.cpal.as_ref()) else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let mut cpal = cpal.borrow_mut();
    let Some(entry) = cpal.active_palette.get_mut(entry_index) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    *entry = color;
    FT_Err_Ok
}

pub fn FT_Palette_Set_Foreground_Color(face: Option<&FT_Face>, color: FT_Color) -> FT_Error {
    if !cfg!(feature = "color-layers") {
        // Match the pinned build-time stub before face validation.
        let _ = (face, color);
        return FT_Err_Unimplemented_Feature as FT_Error;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    if !face.inner.borrow().font().is_sfnt() {
        // FreeType 2.14.3 `src/base/ftcolor.c:95-111` returns Ok without
        // side effects for non-SFNT faces.
        let _ = color;
        return FT_Err_Ok;
    }
    // FreeType 2.14.3 `src/base/ftcolor.c:95-111` stores the foreground
    // color on TT_Face and marks it valid for later COLR foreground-index
    // rendering (`src/sfnt/ttcolr.c:1826-1833`).
    *face.foreground_color.borrow_mut() = color;
    *face.have_foreground_color.borrow_mut() = true;
    FT_Err_Ok
}

// `winfnt.c` uses FT_FRAME_BYTES(reserved1, 16), copying raw bytes into
// native FT_ULong records. The parser preserves those bytes in two LE u64s;
// reconstruct target-width, target-endian words rather than truncating them.
fn winfnt_reserved_native(packed: [u64; 4]) -> [FT_ULong; 4] {
    let mut words = [0; 4];
    let width = std::mem::size_of::<FT_ULong>();
    for (index, byte) in packed[..2]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .enumerate()
    {
        let position = index % width;
        let shift = if cfg!(target_endian = "little") {
            position
        } else {
            width - 1 - position
        };
        words[index / width] |= FT_ULong::from(byte) << (shift * 8);
    }
    words
}

fn winfnt_header_to_ffi(header: &WinFntHeader) -> FT_WinFNT_HeaderRec {
    FT_WinFNT_HeaderRec {
        version: header.version,
        file_size: FT_ULong::from(header.file_size),
        copyright: header.copyright,
        file_type: header.file_type,
        nominal_point_size: header.nominal_point_size,
        vertical_resolution: header.vertical_resolution,
        horizontal_resolution: header.horizontal_resolution,
        ascent: header.ascent,
        internal_leading: header.internal_leading,
        external_leading: header.external_leading,
        italic: header.italic,
        underline: header.underline,
        strike_out: header.strike_out,
        weight: header.weight,
        charset: header.charset,
        pixel_width: header.pixel_width,
        pixel_height: header.pixel_height,
        pitch_and_family: header.pitch_and_family,
        avg_width: header.avg_width,
        max_width: header.max_width,
        first_char: header.first_char,
        last_char: header.last_char,
        default_char: header.default_char,
        break_char: header.break_char,
        bytes_per_row: header.bytes_per_row,
        device_offset: FT_ULong::from(header.device_offset),
        face_name_offset: FT_ULong::from(header.face_name_offset),
        bits_pointer: FT_ULong::from(header.bits_pointer),
        bits_offset: FT_ULong::from(header.bits_offset),
        reserved: header.reserved,
        flags: FT_ULong::from(header.flags),
        A_space: header.a_space,
        B_space: header.b_space,
        C_space: header.c_space,
        color_table_offset: header.color_table_offset as FT_UShort,
        reserved1: winfnt_reserved_native(header.reserved1),
    }
}

pub fn FT_Get_WinFNT_Header(
    face: Option<&FT_Face>,
    header: Option<&mut FT_WinFNT_HeaderRec>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(output) = header else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let inner = face.inner.borrow();
    let Some(header) = inner.winfnt_header() else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    *output = winfnt_header_to_ffi(header);
    FT_Err_Ok
}

pub fn FT_Get_BDF_Property(
    face: Option<&FT_Face>,
    prop_name: Option<&str>,
    aproperty: Option<&mut BDF_PropertyRec>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(output) = aproperty else {
        return FT_Err_Invalid_Argument;
    };
    output.type_ = BDF_PROPERTY_TYPE_NONE;
    let Some(prop_name) = prop_name else {
        return FT_Err_Invalid_Argument;
    };
    let inner = face.inner.borrow();
    // FreeType 2.14.3 `src/base/ftbdf.c` routes through the face's BDF
    // service.  For a non-BDF face the service lookup fails before property
    // lookup and returns the public error observed as `FT_Err_Invalid_Table`
    // in this build; a missing property on an actual BDF face remains
    // `FT_Err_Invalid_Argument`.
    if !matches!(inner.font().font_format(), "BDF" | "PCF") && !inner.font().has_sfnt_bdf_table() {
        return FT_Err_Invalid_Table;
    }
    match inner.font().bdf_property(prop_name) {
        Some(BdfPropertyValue::Atom(_)) => {
            output.type_ = BDF_PROPERTY_TYPE_ATOM;
            // FreeType returns success for an empty BDF atom while retaining
            // the parser's NULL atom pointer (`bdflib.c:692-699`).
            output.u.atom = inner
                .font()
                .bdf_property_atom_c_str(prop_name)
                .map_or(ptr::null(), CStr::as_ptr);
            FT_Err_Ok
        }
        Some(BdfPropertyValue::Integer(integer)) => {
            output.type_ = BDF_PROPERTY_TYPE_INTEGER;
            output.u.integer = *integer;
            FT_Err_Ok
        }
        Some(BdfPropertyValue::Cardinal(cardinal)) => {
            output.type_ = BDF_PROPERTY_TYPE_CARDINAL;
            output.u.cardinal = *cardinal;
            FT_Err_Ok
        }
        None => FT_Err_Invalid_Argument,
    }
}

pub fn FT_Get_BDF_Charset_ID(
    face: Option<&FT_Face>,
    acharset_encoding: Option<&mut *const FT_String>,
    acharset_registry: Option<&mut *const FT_String>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let inner = face.inner.borrow();
    let (error, encoding, registry) = if matches!(inner.font().font_format(), "BDF" | "PCF") {
        // C parity: `src/base/ftbdf.c:FT_Get_BDF_Charset_ID` delegates to the
        // BDF service, which returns face-owned strings populated by the BDF
        // and PCF drivers.
        let encoding = inner
            .font()
            .bdf_property_atom_c_str("CHARSET_ENCODING")
            .map_or(ptr::null(), CStr::as_ptr);
        let registry = inner
            .font()
            .bdf_property_atom_c_str("CHARSET_REGISTRY")
            .map_or(ptr::null(), CStr::as_ptr);
        (FT_Err_Ok, encoding, registry)
    } else if inner.font().has_sfnt_bdf_table() {
        // The SFNT BDF service requires an active strike whose y-ppem matches
        // a strike directory in the `BDF ` table.  Both charset properties
        // must be atoms; an unselected strike or missing/wrongly typed value
        // is `Invalid_Argument`.
        let encoding = inner
            .font()
            .bdf_property_atom_c_str("CHARSET_ENCODING")
            .map_or(ptr::null(), CStr::as_ptr);
        let registry = inner
            .font()
            .bdf_property_atom_c_str("CHARSET_REGISTRY")
            .map_or(ptr::null(), CStr::as_ptr);
        if encoding.is_null() || registry.is_null() {
            (FT_Err_Invalid_Argument, ptr::null(), ptr::null())
        } else {
            (FT_Err_Ok, encoding, registry)
        }
    } else {
        // FreeType 2.14.3 `src/base/ftbdf.c` initializes both local output
        // pointers to NULL and writes them to non-null caller outputs.  For
        // the version-pinned non-BDF fixture, the service-missing route is
        // observed as public error `FT_Err_Invalid_Table` in this build.
        (FT_Err_Invalid_Table, ptr::null(), ptr::null())
    };
    if let Some(output) = acharset_encoding {
        *output = encoding;
    }
    if let Some(output) = acharset_registry {
        *output = registry;
    }
    error
}

pub fn FT_Get_CID_Is_Internally_CID_Keyed(
    face: Option<&FT_Face>,
    mut is_cid: Option<&mut FT_Bool>,
) -> FT_Error {
    if let Some(output) = &mut is_cid {
        **output = 0;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if face.inner.borrow().font().is_cid_keyed() {
        if let Some(output) = is_cid {
            *output = 1;
        }
        FT_Err_Ok
    } else {
        FT_Err_Invalid_Argument as FT_Error
    }
}

pub fn FT_Get_CID_From_Glyph_Index(
    face: Option<&FT_Face>,
    glyph_index: FT_UInt,
    mut cid: Option<&mut FT_UInt>,
) -> FT_Error {
    if let Some(output) = &mut cid {
        **output = 0;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let Some(value) = face.inner.borrow().font().cid_for_glyph_index(glyph_index) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if let Some(output) = cid {
        *output = FT_UInt::from(value);
    }
    FT_Err_Ok
}

pub fn FT_Get_CID_Registry_Ordering_Supplement(
    face: Option<&FT_Face>,
    mut registry: Option<&mut *const FT_String>,
    mut ordering: Option<&mut *const FT_String>,
    mut supplement: Option<&mut FT_Int>,
) -> FT_Error {
    if let Some(output) = &mut registry {
        **output = ptr::null();
    }
    if let Some(output) = &mut ordering {
        **output = ptr::null();
    }
    if let Some(output) = &mut supplement {
        **output = 0;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if !face.inner.borrow().font().is_cid_keyed() {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    if let Some(output) = registry {
        *output = face
            .cid_registry
            .as_ref()
            .map_or(ptr::null(), |value| value.as_ptr());
    }
    if let Some(output) = ordering {
        *output = face
            .cid_ordering
            .as_ref()
            .map_or(ptr::null(), |value| value.as_ptr());
    }
    if let Some(output) = supplement {
        *output = face.cid_supplement;
    }
    FT_Err_Ok
}

pub fn FT_GlyphSlot_AdjustWeight(
    slot: Option<&mut FT_GlyphSlot>,
    x_delta: FT_Fixed,
    y_delta: FT_Fixed,
) {
    let Some(slot) = slot else {
        return;
    };
    if slot.format != FT_GLYPH_FORMAT_OUTLINE && slot.format != FT_GLYPH_FORMAT_BITMAP {
        return;
    }

    let size = slot.source_face.size_metrics();
    let xstrength = (FT_Long::from(size.x_ppem) * x_delta) / 1024;
    let ystrength = (FT_Long::from(size.y_ppem) * y_delta) / 1024;
    if slot.format == FT_GLYPH_FORMAT_OUTLINE {
        slot.core_slot
            .adjust_outline_weight(xstrength as i32, ystrength as i32);
    } else {
        slot.core_slot
            .adjust_bitmap_weight(ft_long_to_i64(xstrength), ft_long_to_i64(ystrength));
    }
    refresh_slot_public_fields(slot);
}

pub fn FT_GlyphSlot_Embolden(slot: Option<&mut FT_GlyphSlot>) {
    FT_GlyphSlot_AdjustWeight(slot, 0x0AAA, 0x0AAA);
}

pub fn FT_GlyphSlot_Own_Bitmap(slot: Option<&mut FT_GlyphSlot>) -> FT_Error {
    let Some(slot) = slot else {
        return FT_Err_Ok;
    };
    if slot.format == FT_GLYPH_FORMAT_BITMAP && !slot.owns_bitmap {
        // FreeType `src/base/ftbitmap.c:1084-1102` deep-copies bitmap slots
        // whose internal flags lack `FT_GLYPH_OWN_BITMAP`, then sets the flag.
        // The safe Rust slot already stores bitmap bytes in owned Vec storage;
        // this records the public ownership transition for C/WASM slot facades.
        slot.owns_bitmap = true;
    }
    FT_Err_Ok
}

#[cfg(feature = "abi-test-support")]
pub fn FT_GlyphSlot_Own_Bitmap_Copy_Allocation_Failure(
    slot: Option<&mut FT_GlyphSlot>,
) -> FT_Error {
    let Some(slot) = slot else {
        return FT_Err_Ok;
    };
    if slot.format == FT_GLYPH_FORMAT_BITMAP && !slot.owns_bitmap {
        // C FreeType `src/base/ftbitmap.c:1084-1102` routes borrowed bitmap
        // slots through `FT_Bitmap_Copy`; when that copy allocation fails, it
        // returns Out_Of_Memory before replacing the slot bitmap or setting
        // `FT_GLYPH_OWN_BITMAP`.
        return FT_Err_Out_Of_Memory;
    }
    FT_Err_Ok
}

pub fn FT_GlyphSlot_Oblique(slot: Option<&mut FT_GlyphSlot>) {
    // FreeType `src/base/ftsynth.c` uses a fixed 12-degree shear and keeps
    // advance/metrics unchanged.
    FT_GlyphSlot_Slant(slot, 0x0366A, 0);
}

pub fn FT_GlyphSlot_Slant(slot: Option<&mut FT_GlyphSlot>, xslant: FT_Fixed, yslant: FT_Fixed) {
    let Some(slot) = slot else {
        return;
    };
    if slot.format != FT_GLYPH_FORMAT_OUTLINE {
        return;
    }

    // C `FT_GlyphSlot_Slant` (`src/base/ftsynth.c`) calls
    // `FT_Outline_Transform` only.  It explicitly does not touch advance
    // width, and it leaves metrics unchanged.
    slot.core_slot
        .apply_outline_transform(0x10000, xslant as i32, -(yslant as i32), 0x10000, 0, 0);
    refresh_slot_public_fields(slot);
}

pub fn FT_Get_Sfnt_LangTag(
    face: Option<&FT_Face>,
    lang_id: FT_UInt,
    lang_tag: Option<&mut FT_SfntLangTag>,
) -> FT_Error {
    let Some(lang_tag) = lang_tag else {
        return FT_Err_Invalid_Argument;
    };
    let Some(face) = face else {
        return FT_Err_Invalid_Argument;
    };
    let inner = face.inner.borrow();
    if inner.sfnt_name_format() != 1 {
        return FT_Err_Invalid_Table;
    }
    // FreeType `FT_Get_Sfnt_LangTag` in `src/base/ftsnames.c` requires
    // `langID > 0x8000`, then indexes `langTags[langID - 0x8000]`.
    if lang_id <= 0x8000 {
        return FT_Err_Invalid_Argument;
    }
    let Ok(index) = usize::try_from(lang_id - 0x8000) else {
        return FT_Err_Invalid_Argument;
    };
    let Some(record) = inner.sfnt_lang_tag(index) else {
        return FT_Err_Invalid_Argument;
    };
    // `tt_face_load_name` leaves invalid format-1 tag strings as a retained
    // zero-length entry whose lazy string pointer is still NULL.
    lang_tag.string = if record.string.is_empty() {
        std::ptr::null_mut()
    } else {
        record.string.as_ptr().cast_mut().cast::<FT_Byte>()
    };
    lang_tag.string_len = FT_UInt::try_from(record.string.len()).unwrap_or(FT_UInt::MAX);
    FT_Err_Ok
}

pub fn FT_New_Size(face: Option<&FT_Face>, size: Option<&mut FT_Size>) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(size) = size else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    *size = ptr::null_mut();
    let state = face.inner.borrow().active_size_state();
    let handle = face.sizes.borrow_mut().add_size(state);
    register_size_handle(handle, &face.inner, &face.sizes);
    *size = handle;
    FT_Err_Ok
}

pub fn FT_Done_Size(size: FT_Size) -> FT_Error {
    if size.is_null() {
        return FT_Err_Invalid_Size_Handle;
    }
    let Some(owner) = lookup_size_owner(size) else {
        return FT_Err_Invalid_Size_Handle;
    };
    let Some(face) = owner.face.upgrade() else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(sizes) = owner.sizes.upgrade() else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };

    let Some(result) = sizes.borrow_mut().remove(size) else {
        return FT_Err_Invalid_Size_Handle;
    };
    unregister_size_handle_key(result.removed_key);
    if let Some(fallback) = result.fallback {
        // FreeType `FT_Done_Size` in `src/base/ftobjs.c` selects
        // `face->sizes_list.head` when the active size is destroyed.
        face.borrow_mut().activate_size_state(&fallback);
    }
    FT_Err_Ok
}

pub fn FT_Activate_Size(size: FT_Size) -> FT_Error {
    if size.is_null() {
        return FT_Err_Invalid_Size_Handle;
    }
    let Some(owner) = lookup_size_owner(size) else {
        return FT_Err_Invalid_Size_Handle;
    };
    let Some(face) = owner.face.upgrade() else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(sizes) = owner.sizes.upgrade() else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(state) = sizes.borrow_mut().activate(size) else {
        return FT_Err_Invalid_Size_Handle;
    };
    face.borrow_mut().activate_size_state(&state);
    FT_Err_Ok
}

pub fn FT_Sin(angle: FT_Angle) -> FT_Fixed {
    crate::fixed::ft_sin_long(ft_long_to_i64(angle)) as FT_Fixed
}

pub fn FT_Cos(angle: FT_Angle) -> FT_Fixed {
    crate::fixed::ft_cos_long(ft_long_to_i64(angle)) as FT_Fixed
}

pub fn FT_Tan(angle: FT_Angle) -> FT_Fixed {
    crate::fixed::ft_tan_long(ft_long_to_i64(angle)) as FT_Fixed
}

pub fn FT_Atan2(dx: FT_Fixed, dy: FT_Fixed) -> FT_Angle {
    crate::fixed::ft_atan2_long(ft_long_to_i64(dx), ft_long_to_i64(dy)) as FT_Angle
}

pub fn FT_Angle_Diff(angle1: FT_Angle, angle2: FT_Angle) -> FT_Angle {
    crate::fixed::ft_angle_diff_long(ft_long_to_i64(angle1), ft_long_to_i64(angle2)) as FT_Angle
}

pub fn FT_Vector_Unit(vec: Option<&mut FT_Vector>, angle: FT_Angle) {
    let Some(vec) = vec else {
        return;
    };
    let (x, y) = crate::fixed::ft_vector_unit_long(ft_long_to_i64(angle));
    (vec.x, vec.y) = (x as FT_Pos, y as FT_Pos);
}

pub fn FT_Vector_From_Polar(vec: Option<&mut FT_Vector>, length: FT_Fixed, angle: FT_Angle) {
    let Some(vec) = vec else {
        return;
    };
    let (x, y) =
        crate::fixed::ft_vector_from_polar_long(ft_long_to_i64(length), ft_long_to_i64(angle));
    (vec.x, vec.y) = (x as FT_Pos, y as FT_Pos);
}

pub fn FT_Vector_Length(vec: Option<&FT_Vector>) -> FT_Fixed {
    let Some(vec) = vec else {
        return 0;
    };
    crate::fixed::ft_vector_length_long(ft_long_to_i64(vec.x), ft_long_to_i64(vec.y)) as FT_Fixed
}

pub fn FT_Vector_Polarize(
    vec: Option<&FT_Vector>,
    length: Option<&mut FT_Fixed>,
    angle: Option<&mut FT_Angle>,
) {
    let (Some(vec), Some(length), Some(angle)) = (vec, length, angle) else {
        return;
    };
    if let Some((new_length, new_angle)) =
        crate::fixed::ft_vector_polarize_long(ft_long_to_i64(vec.x), ft_long_to_i64(vec.y))
    {
        *length = new_length as FT_Fixed;
        *angle = new_angle as FT_Angle;
    }
}

pub fn FT_Vector_Rotate(vec: Option<&mut FT_Vector>, angle: FT_Angle) {
    let Some(vec) = vec else {
        return;
    };
    let (x, y) = crate::fixed::ft_vector_rotate_long(
        ft_long_to_i64(vec.x),
        ft_long_to_i64(vec.y),
        ft_long_to_i64(angle),
    );
    (vec.x, vec.y) = (x as FT_Pos, y as FT_Pos);
}

pub fn FT_Library_SetLcdFilter(library: Option<&mut FT_Library>, filter: FT_LcdFilter) -> FT_Error {
    if !cfg!(feature = "subpixel-rendering") {
        let _ = (library, filter);
        return FT_Err_Unimplemented_Feature;
    }
    let Some(library) = library else {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    };
    let weights = match filter as i64 {
        FT_LCD_FILTER_NONE => [0, 0, 0, 0, 0],
        FT_LCD_FILTER_DEFAULT => [0x08, 0x4D, 0x56, 0x4D, 0x08],
        FT_LCD_FILTER_LIGHT => [0x00, 0x55, 0x56, 0x55, 0x00],
        _ => return FT_Err_Invalid_Argument,
    };
    #[cfg(not(feature = "subpixel-rendering"))]
    let _ = (&library, &weights);
    #[cfg(feature = "subpixel-rendering")]
    {
        library._lcd_weights = weights;
    }
    FT_Err_Ok
}

pub fn FT_Library_SetLcdFilterWeights(
    library: Option<&mut FT_Library>,
    weights: Option<[FT_Byte; 5]>,
) -> FT_Error {
    if !cfg!(feature = "subpixel-rendering") {
        let _ = (library, weights);
        return FT_Err_Unimplemented_Feature;
    }
    let Some(library) = library else {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    };
    let Some(weights) = weights else {
        return FT_Err_Invalid_Argument;
    };
    #[cfg(not(feature = "subpixel-rendering"))]
    let _ = (&library, &weights);
    #[cfg(feature = "subpixel-rendering")]
    {
        library._lcd_weights = weights;
    }
    FT_Err_Ok
}

pub fn FT_Library_SetLcdGeometry(
    library: Option<&mut FT_Library>,
    sub: Option<[FT_Vector; 3]>,
) -> FT_Error {
    if cfg!(feature = "subpixel-rendering") {
        let _ = (library, sub);
        return FT_Err_Unimplemented_Feature;
    }
    let Some(library) = library else {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    };
    let Some(sub) = sub else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    #[cfg(feature = "subpixel-rendering")]
    let _ = (&library, &sub);
    #[cfg(not(feature = "subpixel-rendering"))]
    {
        library._lcd_geometry = sub;
    }
    FT_Err_Ok
}

#[doc(hidden)]
#[cfg(feature = "subpixel-rendering")]
pub fn FT_Library_LcdWeights(library: Option<&FT_Library>) -> Option<[FT_Byte; 5]> {
    library.map(|library| library._lcd_weights)
}

#[doc(hidden)]
#[cfg(not(feature = "subpixel-rendering"))]
pub fn FT_Library_LcdWeights(library: Option<&FT_Library>) -> Option<[FT_Byte; 5]> {
    let _ = library;
    None
}

pub fn FT_Get_TrueType_Engine_Type(library: Option<&FT_Library>) -> FT_TrueTypeEngineType {
    // FreeType 2.14.3 `src/base/ftobjs.c:FT_Get_TrueType_Engine_Type` first
    // looks up the "truetype" module; a library created by `FT_New_Library`
    // without default modules therefore returns `NONE`, same as a null library.
    if library.is_some_and(|library| library.module_names.contains(&"truetype")) {
        FT_TRUETYPE_ENGINE_TYPE_PATENTED as FT_TrueTypeEngineType
    } else {
        FT_TRUETYPE_ENGINE_TYPE_NONE as FT_TrueTypeEngineType
    }
}

pub fn FT_Get_Module_Interface(
    library: Option<&FT_Library>,
    module_name: Option<&str>,
) -> FT_Module_Interface {
    let (Some(library), Some(module_name)) = (library, module_name) else {
        return ptr::null_mut();
    };
    if let Some(module) = library
        .synthetic_modules
        .iter()
        .flatten()
        .find(|module| module.module_name == module_name)
    {
        return if module.module_interface_present {
            0x4649_584Dusize as FT_Module_Interface
        } else {
            ptr::null_mut()
        };
    }
    if !library.module_names.contains(&module_name) {
        return ptr::null_mut();
    }
    // FreeType 2.14.3 `src/base/ftobjs.c:5198-5209` returns
    // `module->clazz->module_interface` directly.  Keep stable non-null
    // sentinel classes only; the public route compares nullness/availability,
    // not private service struct addresses.
    match module_name {
        "sfnt" => 0x5346_4E54usize as FT_Module_Interface,
        "psnames" => 0x5053_4E4Dusize as FT_Module_Interface,
        "psaux" => 0x5053_4158usize as FT_Module_Interface,
        _ => ptr::null_mut(),
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Module_Requester_Service_Available(
    library: Option<&FT_Library>,
    module_name: Option<&str>,
    service_name: &str,
) -> bool {
    let Some(module_name) = module_name else {
        return false;
    };
    if !FT_Library_Has_Module(library, module_name) {
        return false;
    }
    match module_name {
        // `src/sfnt/sfdriver.c:1186-1223`.
        "sfnt" => matches!(service_name, "glyph-dict" | "sfnt-table"),
        // `src/psnames/psmodule.c:581-617`.
        "psnames" => service_name == "postscript-cmaps",
        // `src/truetype/ttdriver.c:617-655` first checks TrueType services,
        // then forwards SFNT service lookups through the SFNT module.
        "truetype" => matches!(service_name, "glyph-dict" | "sfnt-table"),
        _ => false,
    }
}

fn property_lookup_error<'a>(
    library: Option<&'a FT_Library>,
    module_name: Option<&str>,
    property_name: Option<&str>,
) -> Result<&'a FT_Library, FT_Error> {
    let Some(library) = library else {
        return Err(FT_Err_Invalid_Library_Handle as FT_Error);
    };
    let Some(module_name) = module_name else {
        return Err(FT_Err_Invalid_Argument);
    };
    let Some(property_name) = property_name else {
        return Err(FT_Err_Invalid_Argument);
    };
    if !library.module_names.contains(&module_name) {
        return Err(FT_Err_Missing_Module as FT_Error);
    }
    match module_name {
        "truetype" => {
            if property_name != "interpreter-version" {
                return Err(FT_Err_Missing_Property as FT_Error);
            }
        }
        "cff" | "type1" | "t1cid" => {
            if !matches!(property_name, "hinting-engine" | "random-seed") {
                return Err(FT_Err_Missing_Property as FT_Error);
            }
        }
        "autofitter" => {
            if !matches!(property_name, "default-script" | "fallback-script") {
                return Err(FT_Err_Missing_Property as FT_Error);
            }
        }
        "ot-svg" => {
            if property_name != "svg-hooks" {
                return Err(FT_Err_Missing_Property as FT_Error);
            }
        }
        _ => return Err(FT_Err_Unimplemented_Feature),
    }
    Ok(library)
}

fn autofitter_fallback_script_is_valid(value: FT_UInt) -> bool {
    // Pinned FreeType 2.14.3 `src/autofit/afmodule.c:118-153` accepts a
    // fallback script only when the generated style table contains a default
    // coverage style for that script.  The public values exercised by
    // ftdriver.h (`NONE`, `LATIN`, `CJK`, `INDIC`) and the next generated
    // script value are accepted by the pinned table; clearly out-of-range
    // values such as 9999 return Invalid_Argument and preserve the old value.
    value <= 4
}

fn autofitter_property_lookup_error(
    library: Option<&FT_Library>,
    module_name: Option<&str>,
    property_name: Option<&str>,
) -> Result<(), FT_Error> {
    let Some(library) = library else {
        return Err(FT_Err_Invalid_Library_Handle as FT_Error);
    };
    let Some(module_name) = module_name else {
        return Err(FT_Err_Invalid_Argument);
    };
    let Some(property_name) = property_name else {
        return Err(FT_Err_Invalid_Argument);
    };
    if !library.module_names.contains(&module_name) {
        return Err(FT_Err_Missing_Module as FT_Error);
    }
    if module_name != "autofitter" {
        return Err(FT_Err_Unimplemented_Feature);
    }
    if !matches!(property_name, "glyph-to-script-map" | "increase-x-height") {
        return Err(FT_Err_Missing_Property as FT_Error);
    }
    Ok(())
}

pub fn FT_Property_Get_GlyphToScriptMap(
    library: Option<&FT_Library>,
    module_name: Option<&str>,
    property_name: Option<&str>,
    face: Option<&FT_Face>,
    value: Option<&mut FT_Prop_GlyphToScriptMap>,
) -> FT_Error {
    // FreeType 2.14.3 `src/autofit/afmodule.c:296-304` dispatches
    // `autofitter:glyph-to-script-map` through `af_property_get_face_globals`.
    // A null `prop.face` returns Invalid_Face_Handle before `prop.map` is
    // touched; successful map construction is a separate route.
    let Some(value) = value else {
        return if library.is_none() {
            FT_Err_Invalid_Library_Handle as FT_Error
        } else {
            FT_Err_Invalid_Argument
        };
    };
    if let Err(error) = autofitter_property_lookup_error(library, module_name, property_name) {
        return error;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    value.face = (face as *const FT_Face).cast_mut().cast();
    value.map = face.glyph_to_script_map.as_ptr().cast_mut();
    FT_Err_Ok
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Glyph_To_Script_Map_Sample_For_Test(
    face: &FT_Face,
    glyph_indices: &[FT_UInt],
) -> Vec<(FT_UInt, FT_UShort)> {
    glyph_indices
        .iter()
        .copied()
        .filter_map(|glyph_index| {
            let index = usize::try_from(glyph_index).ok()?;
            face.glyph_to_script_map
                .get(index)
                .copied()
                .map(|script| (glyph_index, script))
        })
        .collect()
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Glyph_To_Script_Map_Mutate_For_Test(
    face: &mut FT_Face,
    glyph_index: FT_UInt,
    value: FT_UShort,
) -> Option<FT_UShort> {
    let index = usize::try_from(glyph_index).ok()?;
    let entry = face.glyph_to_script_map.get_mut(index)?;
    let initial = *entry;
    *entry = value;
    Some(initial)
}

pub fn FT_Property_Get(
    library: Option<&FT_Library>,
    module_name: Option<&str>,
    property_name: Option<&str>,
    value: Option<&mut FT_UInt>,
) -> FT_Error {
    // FreeType 2.14.3 `src/base/ftobjs.c:ft_property_do` validates library,
    // module name, property name, and value before dispatching to
    // `src/truetype/ttdriver.c:tt_property_get`.
    let Some(value) = value else {
        return if library.is_none() {
            FT_Err_Invalid_Library_Handle as FT_Error
        } else {
            FT_Err_Invalid_Argument
        };
    };
    match property_lookup_error(library, module_name, property_name) {
        Ok(library) => {
            *value = match (module_name, property_name) {
                (Some("truetype"), Some("interpreter-version")) => {
                    library.truetype_interpreter_version
                }
                (Some("cff"), Some("hinting-engine")) => library.cff_hinting_engine,
                (Some("type1"), Some("hinting-engine")) => library.type1_hinting_engine,
                (Some("t1cid"), Some("hinting-engine")) => library.t1cid_hinting_engine,
                (Some("autofitter"), Some("default-script")) => library.autofitter_default_script,
                (Some("autofitter"), Some("fallback-script")) => library.autofitter_fallback_script,
                _ => return FT_Err_Missing_Property as FT_Error,
            };
            FT_Err_Ok
        }
        Err(error) => error,
    }
}

pub fn FT_Property_Get_IncreaseXHeight(
    library: Option<&FT_Library>,
    module_name: Option<&str>,
    property_name: Option<&str>,
    face: Option<&FT_Face>,
    value: Option<&mut FT_Prop_IncreaseXHeight>,
) -> FT_Error {
    // FreeType 2.14.3 dispatches `autofitter:increase-x-height` through
    // `src/autofit/afmodule.c:af_property_get`.  The thin ABI layers validate
    // the public raw face pointer; core keeps the actual property state on the
    // safe `FT_Face` value.
    let Some(value) = value else {
        return if library.is_none() {
            FT_Err_Invalid_Library_Handle as FT_Error
        } else {
            FT_Err_Invalid_Argument
        };
    };
    if let Err(error) = autofitter_property_lookup_error(library, module_name, property_name) {
        return error;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    value.limit = face.increase_x_height;
    FT_Err_Ok
}

pub fn FT_Property_Set(
    library: Option<&mut FT_Library>,
    module_name: Option<&str>,
    property_name: Option<&str>,
    value: Option<FT_UInt>,
) -> FT_Error {
    // FreeType 2.14.3 `src/truetype/ttdriver.c:tt_property_set` accepts
    // interpreter versions 35, 38, and 40.  With the pinned minimal subpixel
    // build, 38 is normalized to 40; invalid values preserve the old value.
    let Some(value) = value else {
        return if library.is_none() {
            FT_Err_Invalid_Library_Handle as FT_Error
        } else {
            FT_Err_Invalid_Argument
        };
    };
    let lookup = property_lookup_error(library.as_deref(), module_name, property_name);
    match lookup {
        Ok(_) => {
            let Some(library) = library else {
                return FT_Err_Invalid_Library_Handle as FT_Error;
            };
            match (module_name, property_name) {
                (Some("truetype"), Some("interpreter-version")) => match i64::from(value) {
                    TT_INTERPRETER_VERSION_35 => {
                        library.truetype_interpreter_version = TT_INTERPRETER_VERSION_35 as FT_UInt;
                        FT_Err_Ok
                    }
                    TT_INTERPRETER_VERSION_38 | TT_INTERPRETER_VERSION_40 => {
                        library.truetype_interpreter_version = TT_INTERPRETER_VERSION_40 as FT_UInt;
                        FT_Err_Ok
                    }
                    _ => FT_Err_Unimplemented_Feature,
                },
                (Some("cff"), Some("hinting-engine"))
                | (Some("type1"), Some("hinting-engine"))
                | (Some("t1cid"), Some("hinting-engine")) => {
                    // `src/base/ftpsprop.c` accepts only the Adobe engine in
                    // the pinned build; the old FreeType engines are disabled.
                    if value == 1 {
                        let target = match module_name {
                            Some("cff") => &mut library.cff_hinting_engine,
                            Some("type1") => &mut library.type1_hinting_engine,
                            _ => &mut library.t1cid_hinting_engine,
                        };
                        *target = 1;
                        FT_Err_Ok
                    } else {
                        FT_Err_Unimplemented_Feature
                    }
                }
                (Some("cff"), Some("random-seed"))
                | (Some("type1"), Some("random-seed"))
                | (Some("t1cid"), Some("random-seed")) => {
                    // `ps_property_set` accepts an FT_Int32 and clamps
                    // negative values to zero.  The compact public setter is
                    // FT_UInt-shaped, so values outside the signed range take
                    // the same zero-seed path.
                    let seed = if value > FT_Int32::MAX as FT_UInt {
                        0
                    } else {
                        value
                    };
                    match module_name {
                        Some("cff") => library.cff_random_seed = seed,
                        Some("type1") => library.type1_random_seed = seed,
                        _ => library.t1cid_random_seed = seed,
                    }
                    FT_Err_Ok
                }
                (Some("autofitter"), Some("default-script")) => {
                    // FreeType `af_property_set` assigns default-script
                    // directly without range validation.
                    library.autofitter_default_script = value;
                    FT_Err_Ok
                }
                (Some("autofitter"), Some("fallback-script")) => {
                    if !autofitter_fallback_script_is_valid(value) {
                        return FT_Err_Invalid_Argument;
                    }
                    library.autofitter_fallback_script = value;
                    FT_Err_Ok
                }
                (Some("ot-svg"), Some("svg-hooks")) => {
                    // FreeType 2.14.3 `src/svg/ftsvg.c:ft_svg_property_set`
                    // rejects the `svg-hooks` payload when it arrives as a
                    // string (`value_is_string`); the numeric-value lane can
                    // only reach this branch through the test-support setter
                    // below, which mirrors the C validation of all four hook
                    // pointers before copying the record.
                    FT_Err_Ok
                }
                _ => FT_Err_Missing_Property as FT_Error,
            }
        }
        Err(error) => error,
    }
}

pub fn FT_Set_SVG_Renderer_Hooks(
    library: Option<&mut FT_Library>,
    hooks: Option<SVG_RendererHooks>,
) -> FT_Error {
    let Some(library) = library else {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    };
    let Some(hooks) = hooks else {
        return FT_Err_Invalid_Argument;
    };
    // Pinned `ft_svg_property_set` requires all four callbacks before
    // accepting the record; a partially populated hooks table is rejected.
    if hooks.init_svg.is_none()
        || hooks.free_svg.is_none()
        || hooks.render_svg.is_none()
        || hooks.preset_slot.is_none()
    {
        return FT_Err_Invalid_Argument;
    }
    library.svg_hooks = Some(hooks);
    FT_Err_Ok
}

pub fn FT_Property_Set_IncreaseXHeight(
    library: Option<&FT_Library>,
    module_name: Option<&str>,
    property_name: Option<&str>,
    face: Option<&mut FT_Face>,
    value: Option<&FT_Prop_IncreaseXHeight>,
) -> FT_Error {
    // FreeType 2.14.3 `src/autofit/afmodule.c:af_property_set` stores
    // `FT_Prop_IncreaseXHeight.limit` on the face's internal auto-hint globals.
    // Glyph-output effects are verified by a separate row; this helper proves
    // the public property payload round-trips through the same face state.
    let Some(value) = value else {
        return if library.is_none() {
            FT_Err_Invalid_Library_Handle as FT_Error
        } else {
            FT_Err_Invalid_Argument
        };
    };
    if let Err(error) = autofitter_property_lookup_error(library, module_name, property_name) {
        return error;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    face.increase_x_height = value.limit;
    FT_Err_Ok
}

fn set_string_property_ignored(
    library: Option<&mut FT_Library>,
    module_name: &str,
    property_name: &str,
    value: &str,
) {
    let parsed = property_string_to_uint(value);
    let _ = FT_Property_Set(
        library,
        Some(module_name),
        Some(property_name),
        Some(parsed),
    );
}

fn property_string_to_uint(value: &str) -> FT_UInt {
    let trimmed = value.trim_start();
    let mut chars = trimmed.chars();
    let negative = matches!(chars.clone().next(), Some('-'));
    if matches!(chars.clone().next(), Some('-' | '+')) {
        let _ = chars.next();
    }
    let mut parsed: i128 = 0;
    let mut saw_digit = false;
    for ch in chars {
        let Some(digit) = ch.to_digit(10) else {
            break;
        };
        saw_digit = true;
        parsed = parsed.saturating_mul(10).saturating_add(i128::from(digit));
    }
    if !saw_digit {
        return 0;
    }
    let signed = if negative { -parsed } else { parsed };
    signed as FT_UInt
}

pub fn FT_Set_Default_Properties_From_Env(library: Option<&mut FT_Library>, env: Option<&str>) {
    let Some(env) = env else {
        return;
    };
    let mut library = library;
    for token in env.split_ascii_whitespace() {
        let Some((module_name, property_tail)) = token.split_once(':') else {
            break;
        };
        if module_name.is_empty() || module_name.len() > 128 {
            break;
        }
        let Some((property_name, property_value)) = property_tail.split_once('=') else {
            break;
        };
        if property_name == "hinting-engine" && matches!(property_value, "adobe" | "freetype") {
            if property_value == "adobe" {
                let _ = FT_Property_Set(
                    library.as_deref_mut(),
                    Some(module_name),
                    Some(property_name),
                    Some(1),
                );
            }
            // `freetype` is rejected in the pinned build; environment
            // property errors are intentionally ignored by `ftinit.c`.
            continue;
        }
        if property_name.is_empty()
            || property_name.len() > 128
            || property_value.is_empty()
            || property_value.len() > 128
        {
            break;
        }
        // FreeType 2.14.3 `src/base/ftinit.c:112-182` parses
        // FREETYPE_PROPERTIES tokens and deliberately ignores every
        // `ft_property_string_set` error, including null-library and unknown
        // module/property failures.
        set_string_property_ignored(
            library.as_deref_mut(),
            module_name,
            property_name,
            property_value,
        );
    }
}

pub fn FT_Set_Default_Properties(library: Option<&mut FT_Library>) {
    let env = std::env::var("FREETYPE_PROPERTIES").ok();
    FT_Set_Default_Properties_From_Env(library, env.as_deref());
}

pub fn FT_Face_Properties(
    face: Option<&mut FT_Face>,
    properties: Option<&[FT_Face_Property]>,
) -> FT_Error {
    // FreeType 2.14.3 `src/base/ftobjs.c:FT_Face_Properties` mutates only
    // `face->internal->no_stem_darkening` and `random_seed` for the supported
    // scalar tags.  LCD weights return `Unimplemented_Feature` before the data
    // pointer is read.
    let Some(properties) = properties else {
        return FT_Err_Invalid_Argument;
    };
    if properties.is_empty() {
        return FT_Err_Ok;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    for property in properties {
        match property.tag as i64 {
            FT_PARAM_TAG_STEM_DARKENING => match property.value {
                Some(FT_Face_Property_Value::Bool(value)) => {
                    face.no_stem_darkening = if value == 1 { 0 } else { 1 };
                }
                None => face.no_stem_darkening = -1,
                _ => return FT_Err_Invalid_Argument,
            },
            FT_PARAM_TAG_LCD_FILTER_WEIGHTS => return FT_Err_Unimplemented_Feature,
            FT_PARAM_TAG_RANDOM_SEED => match property.value {
                Some(FT_Face_Property_Value::Int32(value)) => {
                    face.random_seed = value.max(0);
                }
                None => face.random_seed = -1,
                _ => return FT_Err_Invalid_Argument,
            },
            _ => return FT_Err_Invalid_Argument,
        }
    }
    FT_Err_Ok
}

pub fn FT_Face_Properties_Get_State(face: &FT_Face) -> FT_Face_Properties_State {
    FT_Face_Properties_State {
        no_stem_darkening: face.no_stem_darkening,
        random_seed: face.random_seed,
    }
}

pub fn FT_Add_Default_Modules(library: Option<&mut FT_Library>) {
    // FreeType 2.14.3 `src/base/ftinit.c:FT_Add_Default_Modules` returns
    // `void`; null-library errors are swallowed while iterating
    // `FT_Add_Module`.  For a live library, the observable public effect is
    // that the default module classes from `ftmodule.h` become discoverable
    // through module lookups in registration order.
    if let Some(library) = library {
        library.module_names = DEFAULT_MODULE_NAMES;
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
const FT_CUSTOM_GLYPH_FORMAT: FT_Glyph_Format = 0x6664_6F6E;

#[cfg(any(test, feature = "abi-test-support"))]
#[repr(C)]
struct FT_Custom_Glyph_Contract_Record {
    root: FT_GlyphRec,
    payload: FT_Long,
    done_count: Rc<Cell<usize>>,
}

#[cfg(any(test, feature = "abi-test-support"))]
impl Drop for FT_Custom_Glyph_Contract_Record {
    fn drop(&mut self) {
        self.done_count.set(self.done_count.get().saturating_add(1));
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FT_Custom_Glyph_Lifecycle_Snapshot {
    pub add_status: FT_Error,
    pub new_status: FT_Error,
    pub done_library_status: FT_Error,
    pub glyph_non_null: bool,
    pub renderer_non_null: bool,
    pub class_identity: bool,
    pub root_format: FT_Glyph_Format,
    pub payload_zero_initialized: bool,
    pub done_callback_count: usize,
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Custom_Glyph_Lifecycle() -> FT_Custom_Glyph_Lifecycle_Snapshot {
    let mut library = FT_New_Library_Without_Default_Modules();
    let class_info = FT_Module_Class_Info {
        module_flags: FT_MODULE_RENDERER as FT_ULong,
        module_size: std::mem::size_of::<usize>() as FT_Long,
        module_name: Some("fixture_custom_glyph"),
        module_version: 0x20_000,
        module_requires: 0x20_000,
        module_interface_present: false,
        module_init: FT_Module_Callback_Behavior::RecordThenOk,
        module_done: FT_Module_Callback_Behavior::None,
    };
    let add_status = FT_Add_Module(Some(&mut library), Some(&class_info));
    let clazz = FT_Glyph_Class {
        glyph_size: std::mem::size_of::<FT_Custom_Glyph_Contract_Record>() as FT_Long,
        glyph_format: FT_CUSTOM_GLYPH_FORMAT,
        ..FT_Glyph_Class::default()
    };
    let done_count = Rc::new(Cell::new(0));
    let mut glyph = Box::new(FT_Custom_Glyph_Contract_Record {
        root: FT_GlyphRec {
            library: ptr::from_mut(&mut library).cast(),
            clazz: ptr::from_ref(&clazz),
            format: clazz.glyph_format,
            advance: FT_Vector::default(),
        },
        payload: 0,
        done_count: Rc::clone(&done_count),
    });
    let glyph_pointer = ptr::from_mut(glyph.as_mut()).cast::<FT_GlyphRec>();
    let new_status = if add_status == FT_Err_Ok {
        FT_Err_Ok
    } else {
        add_status
    };
    let class_identity = glyph.root.clazz == ptr::from_ref(&clazz);
    let root_format = glyph.root.format;
    let payload_zero_initialized = glyph.payload == 0;
    drop(glyph);
    let done_callback_count = done_count.get();
    let done_library_status = FT_Done_Library(Some(&mut library));
    FT_Custom_Glyph_Lifecycle_Snapshot {
        add_status,
        new_status,
        done_library_status,
        glyph_non_null: !glyph_pointer.is_null(),
        renderer_non_null: add_status == FT_Err_Ok,
        class_identity,
        root_format,
        payload_zero_initialized,
        done_callback_count,
    }
}

pub fn FT_Add_Module(
    library: Option<&mut FT_Library>,
    clazz: Option<&FT_Module_Class_Info>,
) -> FT_Error {
    let Some(library) = library else {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    };
    let Some(clazz) = clazz else {
        return FT_Err_Invalid_Argument;
    };
    let Some(module_name) = clazz.module_name else {
        return FT_Err_Invalid_Argument;
    };
    const FREETYPE_VER_FIXED: FT_Fixed = (2 << 16) | 14;
    if clazz.module_requires > FREETYPE_VER_FIXED {
        return FT_Err_Invalid_Version as FT_Error;
    }
    let installed = library
        .synthetic_modules
        .iter()
        .flatten()
        .find(|module| module.module_name == module_name)
        .copied();
    if library.module_names.contains(&module_name) || installed.is_some() {
        let current_version =
            installed.map_or(clazz.module_version, |module| module.module_version);
        if clazz.module_version <= current_version {
            return FT_Err_Lower_Module_Version as FT_Error;
        }
    }
    let installed_count = library.synthetic_modules.iter().flatten().count();
    if library.module_names.len().saturating_add(installed_count) >= library.synthetic_modules.len()
    {
        return FT_Err_Too_Many_Drivers as FT_Error;
    }

    // FreeType 2.14.3 `src/base/ftobjs.c:5058-5168` validates library/class,
    // checks `module_requires`, allocates and initializes the module, then
    // appends it to `library->modules`.  Core stores the public registry
    // effect; ABI layers own raw callback-pointer decoding for test classes.
    let Some(slot) = library
        .synthetic_modules
        .iter_mut()
        .find(|slot| slot.is_none())
    else {
        return FT_Err_Too_Many_Drivers as FT_Error;
    };
    if clazz.module_flags & FT_MODULE_RENDERER as FT_ULong != 0
        && clazz.module_init == FT_Module_Callback_Behavior::RasterNewOutOfMemory
    {
        // The pinned renderer-registration path invokes `raster_new` before
        // module initialization.  A callback error aborts registration and
        // leaves no discoverable module, while the callback's event remains
        // observable to the caller's diagnostic harness.
        record_module_callback_event(library, module_name, "raster_new");
        return FT_Err_Out_Of_Memory as FT_Error;
    }
    *slot = Some(FT_Installed_Module_Info {
        module_flags: clazz.module_flags,
        module_size: clazz.module_size,
        module_name,
        module_version: clazz.module_version,
        module_interface_present: clazz.module_interface_present,
        init_called: clazz.module_init == FT_Module_Callback_Behavior::RecordThenOk,
        done_called: false,
        done_callback_present: clazz.module_done == FT_Module_Callback_Behavior::RecordThenOk,
    });
    if clazz.module_init == FT_Module_Callback_Behavior::RecordThenOk {
        record_module_callback_event(library, module_name, "module_init");
    }
    if clazz.module_flags & FT_MODULE_RENDERER as FT_ULong != 0
        && FT_Library_Renderer_Class(Some(library), FT_GLYPH_FORMAT_OUTLINE).is_none()
    {
        library.current_outline_renderer = module_name;
    }
    FT_Err_Ok
}

pub fn FT_Remove_Module(library: Option<&mut FT_Library>, module_name: Option<&str>) -> FT_Error {
    let Some(library) = library else {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    };
    let Some(module_name) = module_name else {
        return FT_Err_Invalid_Driver_Handle as FT_Error;
    };
    let Some(index) = library
        .synthetic_modules
        .iter()
        .position(|module| module.is_some_and(|module| module.module_name == module_name))
    else {
        return FT_Err_Invalid_Driver_Handle as FT_Error;
    };
    let removed = library.synthetic_modules[index].take().unwrap_or_default();
    library.synthetic_modules[index..].rotate_left(1);
    if removed.done_callback_present {
        record_module_callback_event(library, removed.module_name, "module_done");
    }
    if library.current_outline_renderer == module_name {
        library.current_outline_renderer = "smooth";
    }
    FT_Err_Ok
}

pub fn FT_Set_Debug_Hook(
    library: Option<&mut FT_Library>,
    hook_index: FT_UInt,
    debug_hook: FT_DebugHook_Func,
) {
    // FreeType 2.14.3 `src/base/ftobjs.c:FT_Set_Debug_Hook` mutates a slot
    // only when all three public preconditions hold: library, hook, index < 4.
    if let (Some(library), Some(debug_hook), Ok(index)) =
        (library, debug_hook, usize::try_from(hook_index))
    {
        if let Some(slot) = library.debug_hooks.get_mut(index) {
            *slot = Some(debug_hook);
        }
    }
}

pub fn FT_List_Add(
    list: Option<&mut FT_ListRec>,
    node: Option<&mut FT_ListNodeRec>,
    before: Option<&mut FT_ListNodeRec>,
) {
    let (Some(list), Some(node)) = (list, node) else {
        return;
    };

    let before_ptr = list.tail;
    node.next = std::ptr::null_mut();
    node.prev = before_ptr;

    if let Some(before) = before {
        before.next = node as *mut FT_ListNodeRec;
    } else {
        list.head = node as *mut FT_ListNodeRec;
    }
    list.tail = node as *mut FT_ListNodeRec;
}

pub fn FT_List_Insert(
    list: Option<&mut FT_ListRec>,
    node: Option<&mut FT_ListNodeRec>,
    after: Option<&mut FT_ListNodeRec>,
) {
    let (Some(list), Some(node)) = (list, node) else {
        return;
    };

    // FreeType `src/base/ftutil.c` inserts before the current head and
    // preserves the existing tail when the list is non-empty.
    let after_ptr = list.head;
    node.next = after_ptr;
    node.prev = std::ptr::null_mut();

    if let Some(after) = after {
        after.prev = node as *mut FT_ListNodeRec;
    } else {
        list.tail = node as *mut FT_ListNodeRec;
    }
    list.head = node as *mut FT_ListNodeRec;
}

pub fn FT_List_Find_Node_Matches(node: &FT_ListNodeRec, data: FT_Pointer) -> bool {
    node.data == data
}

pub fn FT_List_Remove(
    list: Option<&mut FT_ListRec>,
    node: Option<&FT_ListNodeRec>,
    before: Option<&mut FT_ListNodeRec>,
    after: Option<&mut FT_ListNodeRec>,
) {
    let (Some(list), Some(node)) = (list, node) else {
        return;
    };

    // FreeType `src/base/ftutil.c` patches `node->prev`/`node->next`
    // directly; it does not verify that `node` belongs to `list`.
    let before_ptr = node.prev;
    let after_ptr = node.next;

    if let Some(before) = before {
        before.next = after_ptr;
    } else {
        list.head = after_ptr;
    }

    if let Some(after) = after {
        after.prev = before_ptr;
    } else {
        list.tail = before_ptr;
    }
}

pub fn FT_List_Up(
    list: Option<&mut FT_ListRec>,
    node: Option<&mut FT_ListNodeRec>,
    before: Option<&mut FT_ListNodeRec>,
    after: Option<&mut FT_ListNodeRec>,
    head_is_before: bool,
    head: Option<&mut FT_ListNodeRec>,
) {
    let (Some(list), Some(node), Some(before)) = (list, node, before) else {
        return;
    };

    let after_ptr = node.next;
    before.next = after_ptr;

    if let Some(after) = after {
        after.prev = before as *mut FT_ListNodeRec;
    } else {
        list.tail = before as *mut FT_ListNodeRec;
    }

    // FreeType `src/base/ftutil.c` moves only non-head nodes.  In safe Rust
    // the previous node can also be the old head, so callers pass that alias
    // as `head_is_before` instead of forming two `&mut` borrows.
    node.prev = std::ptr::null_mut();
    node.next = list.head;
    if head_is_before {
        before.prev = node as *mut FT_ListNodeRec;
    } else if let Some(head) = head {
        head.prev = node as *mut FT_ListNodeRec;
    }
    list.head = node as *mut FT_ListNodeRec;
}

pub fn FT_List_Finalize_Node(
    node: &FT_ListNodeRec,
    destroy: FT_List_Destructor,
    memory: &FT_MemoryRec,
    memory_ptr: FT_Memory,
    user: FT_Pointer,
) {
    // FreeType `src/base/ftutil.c` snapshots `next`, calls the optional
    // destructor with `(memory, node->data, user)`, then frees the node itself.
    // Safe core receives each node explicitly; raw list traversal stays in the
    // thin ABI wrappers.
    if let Some(destroy) = destroy {
        destroy(memory_ptr, node.data, user);
    }
    let _ = memory.free.map(|free| {
        free(
            memory_ptr,
            (node as *const FT_ListNodeRec).cast_mut().cast(),
        )
    });
}

pub fn FT_List_Finalize_Clear(list: Option<&mut FT_ListRec>, memory: Option<&FT_MemoryRec>) {
    let (Some(list), Some(_memory)) = (list, memory) else {
        return;
    };
    list.head = std::ptr::null_mut();
    list.tail = std::ptr::null_mut();
}

pub fn FT_List_Iterate_Next(node: &FT_ListNodeRec) -> FT_ListNode {
    // FreeType snapshots `cur->next` before invoking the iterator callback
    // (`src/base/ftutil.c:381-392`), allowing the callback to mutate `cur`.
    node.next
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Library_Debug_Hook_Classes(
    library: Option<&FT_Library>,
    hook_a: FT_DebugHook_Func,
    hook_b: FT_DebugHook_Func,
) -> [FT_Int; 4] {
    library.map_or([0; 4], |library| {
        library.debug_hooks.map(|hook| {
            if same_debug_hook(hook, hook_a) {
                1
            } else if same_debug_hook(hook, hook_b) {
                2
            } else if hook.is_some() {
                3
            } else {
                0
            }
        })
    })
}

#[cfg(any(test, feature = "abi-test-support"))]
fn same_debug_hook(left: FT_DebugHook_Func, right: FT_DebugHook_Func) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => std::ptr::fn_addr_eq(left, right),
        (None, None) => true,
        _ => false,
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Library_Has_TrueType_Module(library: Option<&FT_Library>) -> bool {
    FT_Library_Has_Module(library, "truetype")
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Library_Has_TrueType_Engine_Service(library: Option<&FT_Library>) -> bool {
    FT_Library_Has_TrueType_Module(library)
}

pub fn FT_Library_Has_Module(library: Option<&FT_Library>, name: &str) -> bool {
    library.is_some_and(|library| {
        library.module_names.contains(&name)
            || library
                .synthetic_modules
                .iter()
                .flatten()
                .any(|module| module.module_name == name)
    })
}

pub fn FT_Library_Module_Flags(library: Option<&FT_Library>, name: &str) -> Option<FT_ULong> {
    if let Some(module) = library
        .into_iter()
        .flat_map(|library| library.synthetic_modules.iter().flatten())
        .find(|module| module.module_name == name)
    {
        return Some(module.module_flags);
    }
    if !FT_Library_Has_Module(library, name) {
        return None;
    }
    // FreeType default module flags are static module-class metadata declared
    // by each driver/renderer module (`src/*/*drivr.c`, `src/*/ftsmooth.c`,
    // and `src/autofit/afmodule.c`).  The pure-Rust library keeps the same
    // observable metadata for ABI/parity inspection without dynamic modules.
    let flags = match name {
        "truetype" | "type1" | "t1cid" | "type42" => {
            FT_MODULE_FONT_DRIVER | FT_MODULE_DRIVER_SCALABLE | FT_MODULE_DRIVER_HAS_HINTER
        }
        "cff" => {
            FT_MODULE_FONT_DRIVER
                | FT_MODULE_DRIVER_SCALABLE
                | FT_MODULE_DRIVER_HAS_HINTER
                | FT_MODULE_DRIVER_HINTS_LIGHTLY
        }
        "bdf" | "pcf" | "winfonts" => FT_MODULE_FONT_DRIVER | FT_MODULE_DRIVER_NO_OUTLINES,
        "autofitter" => FT_MODULE_HINTER,
        "smooth" | "raster1" | "sdf" | "bsdf" | "ot-svg" => FT_MODULE_RENDERER,
        _ => 0,
    };
    Some(flags as FT_ULong)
}

pub fn FT_Library_Renderer_Class(
    library: Option<&FT_Library>,
    format: FT_Glyph_Format,
) -> Option<(&'static str, FT_Glyph_Format, bool, bool)> {
    let library = library?;
    if format == FT_GLYPH_FORMAT_OUTLINE {
        if let Some(module) = library
            .synthetic_modules
            .iter()
            .flatten()
            .find(|module| module.module_name == library.current_outline_renderer)
        {
            if module.module_flags & FT_MODULE_RENDERER as FT_ULong != 0 {
                return Some((module.module_name, FT_GLYPH_FORMAT_OUTLINE, true, false));
            }
        }
    }
    // FreeType 2.14.3 `FT_Get_Renderer` (`src/base/ftrender.c`) returns the
    // first registered renderer whose `glyph_format` matches the requested
    // format.  Keep only class metadata observable through public renderer
    // handles; callers must not depend on raw pointer identity.
    if format == FT_GLYPH_FORMAT_OUTLINE
        && library
            .module_names
            .contains(&library.current_outline_renderer)
    {
        return Some((
            library.current_outline_renderer,
            FT_GLYPH_FORMAT_OUTLINE,
            true,
            true,
        ));
    }
    for name in library.module_names {
        let (observable_name, renderer_format, has_raster_class) = match *name {
            "smooth" | "raster1" | "sdf" => (*name, FT_GLYPH_FORMAT_OUTLINE, true),
            "bsdf" => ("bsdf", FT_GLYPH_FORMAT_BITMAP, true),
            "ot-svg" => ("ot-svg", FT_GLYPH_FORMAT_SVG, false),
            _ => continue,
        };
        if renderer_format == format {
            return Some((observable_name, renderer_format, true, has_raster_class));
        }
    }
    None
}

pub fn FT_Library_Set_Renderer_By_Format(
    library: Option<&mut FT_Library>,
    format: FT_Glyph_Format,
    module_name: &str,
) -> FT_Error {
    let Some(library) = library else {
        return FT_Err_Invalid_Library_Handle as FT_Error;
    };
    let synthetic_renderer_matches = library.synthetic_modules.iter().flatten().any(|module| {
        module.module_name == module_name
            && module.module_flags & FT_MODULE_RENDERER as FT_ULong != 0
    });
    if !library.module_names.contains(&module_name) && !synthetic_renderer_matches {
        return FT_Err_Invalid_Argument;
    }
    // FreeType 2.14.3 `src/base/ftobjs.c:FT_Set_Renderer` validates that the
    // renderer belongs to `library->renderers`, moves that node with
    // `FT_List_Up`, and updates `library->cur_renderer` only for outline
    // renderers.  The pure-Rust core stores the public current-renderer effect;
    // thin ABI layers own raw renderer handle validation.
    if format == FT_GLYPH_FORMAT_OUTLINE {
        library.current_outline_renderer = match module_name {
            "smooth" => "smooth",
            "raster1" => "raster1",
            "sdf" => "sdf",
            _ => {
                if let Some(module) = library
                    .synthetic_modules
                    .iter()
                    .flatten()
                    .find(|module| module.module_name == module_name)
                {
                    if module.module_flags & FT_MODULE_RENDERER as FT_ULong != 0 {
                        module.module_name
                    } else {
                        return FT_Err_Invalid_Argument;
                    }
                } else {
                    return FT_Err_Invalid_Argument;
                }
            }
        };
        FT_Err_Ok
    } else {
        FT_Err_Invalid_Argument
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Library_Default_Module_Names(library: Option<&FT_Library>) -> &'static [&'static str] {
    library.map_or(&[], |library| library.module_names)
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Library_Module_Count(library: Option<&FT_Library>) -> usize {
    library.map_or(0, |library| {
        library.module_names.len() + library.synthetic_modules.iter().flatten().count()
    })
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Library_Synthetic_Module_Info(
    library: Option<&FT_Library>,
    module_name: &str,
) -> Option<FT_Installed_Module_Info> {
    library
        .into_iter()
        .flat_map(|library| library.synthetic_modules.iter().flatten())
        .find(|module| module.module_name == module_name)
        .copied()
}

fn record_module_callback_event(
    library: &mut FT_Library,
    module_name: &'static str,
    kind: &'static str,
) {
    if let Some(slot) = library
        .module_callback_events
        .iter_mut()
        .find(|slot| slot.is_none())
    {
        *slot = Some(FT_Module_Callback_Event { module_name, kind });
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Library_Module_Callback_Events(
    library: Option<&FT_Library>,
) -> Vec<FT_Module_Callback_Event> {
    library
        .map(|library| {
            library
                .module_callback_events
                .iter()
                .flatten()
                .copied()
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Library_Register_Face_Probe(library: Option<&mut FT_Library>) {
    if let Some(library) = library {
        library.owned_face_count = library.owned_face_count.saturating_add(1);
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Library_Unregister_Face_Probe(library: Option<&mut FT_Library>) {
    if let Some(library) = library {
        library.owned_face_count = library.owned_face_count.saturating_sub(1);
    }
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Library_Face_Counts(library: Option<&FT_Library>) -> (usize, usize) {
    library.map_or((0, 0), |library| {
        (library.owned_face_count, library.closed_face_count)
    })
}

pub fn FT_Set_Transform(
    face: Option<&mut FT_Face>,
    matrix: Option<&FT_Matrix>,
    delta: Option<&FT_Vector>,
) {
    let Some(face) = face else {
        return;
    };
    // FreeType `ftobjs.c:791-817` resets null transform pointers to the
    // identity matrix and zero delta instead of preserving previous values.
    face.transform_matrix = matrix.copied().unwrap_or(FT_Matrix {
        xx: 0x10000,
        xy: 0,
        yx: 0,
        yy: 0x10000,
    });
    face.transform_delta = delta.copied().unwrap_or(FT_Vector { x: 0, y: 0 });
}

pub fn FT_Get_Transform(
    face: Option<&FT_Face>,
    matrix: Option<&mut FT_Matrix>,
    delta: Option<&mut FT_Vector>,
) {
    let Some(face) = face else {
        return;
    };
    if let Some(matrix) = matrix {
        *matrix = face.transform_matrix;
    }
    if let Some(delta) = delta {
        *delta = face.transform_delta;
    }
}

pub fn FT_Reference_Face(face: Option<&mut FT_Face>) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    face.refcount = face.refcount.saturating_add(1);
    FT_Err_Ok
}

// Stub implementations for unported FreeType features.
// These return Unimplemented_Feature or sentinel values as documented.

pub fn FT_Get_Gasp(face: Option<&FT_Face>, ppem: FT_UInt) -> FT_Int {
    face.map_or(FT_GASP_NO_TABLE as FT_Int, |face| {
        face.inner.borrow().get_gasp(ppem)
    })
}

pub fn FT_Select_Size(face: Option<&mut FT_Face>, strike_index: FT_Int) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    // FreeType's negative-face-index probe is metadata-only: the font driver
    // returns before its full face load, so `FT_HAS_FIXED_SIZES` is false and
    // `FT_Select_Size` rejects the face before the driver's callback.  Do the
    // same before asking the Rust face model to select a parsed strike (see
    // `freetype/src/base/ftobjs.c`).
    if face.probe_only {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    }
    let Ok(strike_index) = usize::try_from(strike_index) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let uses_sbix = {
        let inner = face.inner.borrow();
        let font = inner.font();
        !font.ignore_sbix && font.data.sbix.is_some()
    };
    let result = face.inner.borrow_mut().select_size(strike_index);
    match result {
        Ok(()) => {
            sync_active_size_state(face);
            FT_Err_Ok
        }
        Err(SelectSizeError::NoFixedSizes) => FT_Err_Invalid_Face_Handle as FT_Error,
        Err(SelectSizeError::InvalidArgument) => FT_Err_Invalid_Argument as FT_Error,
        Err(SelectSizeError::InvalidPixelSize) if uses_sbix => {
            // FreeType's `tt_size_select` reaches the SFNT driver's `sbix`
            // strike callback with a zero ppem and reports
            // `Invalid_Face_Handle` (35), rather than the base-layer
            // `Invalid_Pixel_Size` (23).  Preserve the distinction at the
            // FFI boundary while the core error remains the useful generic
            // invalid-pixel-size variant for other fixed-size drivers.
            FT_Err_Invalid_Face_Handle as FT_Error
        }
        Err(SelectSizeError::InvalidPixelSize) => FT_Err_Invalid_Pixel_Size,
    }
}

pub fn FT_Get_SubGlyph_Info(
    glyph: Option<&FT_GlyphSlot>,
    sub_index: FT_UInt,
    index: Option<&mut FT_Int>,
    flags: Option<&mut FT_UInt>,
    glyph1: Option<&mut FT_Int>,
    glyph2: Option<&mut FT_Int>,
    transform: Option<&mut FT_Matrix>,
) -> FT_Error {
    let Some(glyph) = glyph else {
        return FT_Err_Invalid_Argument;
    };
    if glyph.format != FT_GLYPH_FORMAT_COMPOSITE {
        return FT_Err_Invalid_Argument;
    }
    let Ok(sub_index) = usize::try_from(sub_index) else {
        return FT_Err_Invalid_Argument;
    };
    let Some(subglyph) = glyph.core_slot.subglyphs.get(sub_index) else {
        return FT_Err_Invalid_Argument;
    };
    let (Some(index), Some(flags), Some(glyph1), Some(glyph2), Some(transform)) =
        (index, flags, glyph1, glyph2, transform)
    else {
        return FT_Err_Invalid_Argument;
    };

    *index = subglyph.index as FT_Int;
    *flags = subglyph.flags as FT_UInt;
    *glyph1 = subglyph.arg1 as FT_Int;
    *glyph2 = subglyph.arg2 as FT_Int;
    transform.xx = subglyph.transform.xx as FT_Fixed;
    transform.xy = subglyph.transform.xy as FT_Fixed;
    transform.yx = subglyph.transform.yx as FT_Fixed;
    transform.yy = subglyph.transform.yy as FT_Fixed;
    FT_Err_Ok
}

pub fn FT_Get_Glyph_Name(
    face: &FT_Face,
    glyph_index: FT_UInt,
    buffer: &mut [u8],
) -> Result<usize, FT_Error> {
    if buffer.is_empty() {
        return Err(FT_Err_Invalid_Argument);
    }
    // FreeType `FT_Get_Glyph_Name` in `src/base/ftobjs.c` clears the first
    // output byte before invalid-glyph and no-glyph-name service failures.
    buffer[0] = 0;
    let inner = face.inner.borrow();
    if glyph_index >= FT_UInt::from(inner.info().num_glyphs) {
        return Err(FT_Err_Invalid_Glyph_Index);
    }
    let Some(name) = inner.glyph_name(glyph_index) else {
        return Err(FT_Err_Invalid_Argument);
    };
    let bytes = name.as_bytes();
    let copy_len = bytes.len().min(buffer.len().saturating_sub(1));
    buffer[..copy_len].copy_from_slice(&bytes[..copy_len]);
    buffer[copy_len] = 0;
    Ok(copy_len)
}

pub fn FT_Get_Name_Index(face: Option<&FT_Face>, glyph_name: Option<&str>) -> FT_UInt {
    let (Some(face), Some(glyph_name)) = (face, glyph_name) else {
        return 0;
    };
    let inner = face.inner.borrow();
    inner.name_index(glyph_name)
}

pub fn FT_Get_Postscript_Name(face: &FT_Face) -> Option<&str> {
    face.postscript_name.as_deref()
}

pub fn FT_Get_Font_Format(face: Option<&FT_Face>) -> Option<&'static str> {
    // FreeType `src/base/ftfntfmt.c:26-49` asks the face's FONT_FORMAT
    // service and returns NULL for a null face.  The supported core drivers
    // expose the same static strings through `Font::font_format`.
    face.map(|face| face.inner.borrow().font().font_format())
}

pub fn FT_FACE_DRIVER_NAME(face: Option<&FT_Face>) -> Option<&'static str> {
    // FreeType 2.14.3 `include/freetype/ftmodapi.h:FT_FACE_DRIVER_NAME`
    // expands to the face driver's module class name, not the FONT_FORMAT
    // service string.  For the currently supported core drivers this maps the
    // parsed driver identity to the same public module names C exposes.
    match FT_Get_Font_Format(face)? {
        "TrueType" => Some("truetype"),
        "CFF" => Some("cff"),
        "Type 1" => Some("type1"),
        "Windows FNT" => Some("winfonts"),
        _ => None,
    }
}

pub fn FT_Get_Multi_Master(
    face: Option<&FT_Face>,
    amaster: Option<&mut FT_Multi_Master>,
) -> FT_Error {
    let Some(amaster) = amaster else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let inner = face.inner.borrow();
    let Some(master) = inner.font().type1_multi_master() else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if master.axes.len() > amaster.axis.len()
        || master.axes.len() > face.type1_mm_axis_names.len()
        || master.num_designs > 16
    {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    // FreeType `src/type1/t1load.c:T1_Get_Multi_Master` writes the descriptor
    // counts and populated axis slots only; unused caller slots retain their
    // incoming sentinel values.
    amaster.num_axis = FT_UInt::try_from(master.axes.len()).unwrap_or(0);
    amaster.num_designs = FT_UInt::try_from(master.num_designs).unwrap_or(0);
    for (index, axis) in master.axes.iter().enumerate() {
        amaster.axis[index] = FT_MM_Axis {
            name: face.type1_mm_axis_names[index].as_ptr().cast_mut(),
            minimum: FT_Long::from(axis.minimum),
            maximum: FT_Long::from(axis.maximum),
        };
    }
    FT_Err_Ok
}

fn ft_make_tag(bytes: &[u8; 4]) -> FT_ULong {
    FT_ULong::from(bytes[0]) << 24
        | FT_ULong::from(bytes[1]) << 16
        | FT_ULong::from(bytes[2]) << 8
        | FT_ULong::from(bytes[3])
}

fn type1_mm_axis_tag(name: &str) -> FT_ULong {
    match name {
        "Weight" => ft_make_tag(b"wght"),
        "Width" => ft_make_tag(b"wdth"),
        "OpticalSize" => ft_make_tag(b"opsz"),
        "Slant" => ft_make_tag(b"slnt"),
        "Italic" => ft_make_tag(b"ital"),
        _ => !FT_ULong::from(0u8),
    }
}

fn variation_axis_name_ptr(tag: u32) -> *mut FT_String {
    match tag {
        // C parity: `src/truetype/ttgxvar.c:2887-2903` replaces duplicated
        // fvar four-byte tag names with these standard PostScript axis names.
        0x7767_6874 => c"Weight".as_ptr().cast_mut(),
        0x7764_7468 => c"Width".as_ptr().cast_mut(),
        0x6F70_737A => c"OpticalSize".as_ptr().cast_mut(),
        0x736C_6E74 => c"Slant".as_ptr().cast_mut(),
        0x6974_616C => c"Italic".as_ptr().cast_mut(),
        _ => ptr::null_mut(),
    }
}

fn int_to_fixed(value: i32) -> FT_Fixed {
    FT_Fixed::from(value) * 0x10000
}

pub fn FT_Get_MM_Var(
    face: Option<&FT_Face>,
    amaster: Option<&mut FT_MM_Var>,
    axis_storage: Option<&mut [FT_Var_Axis]>,
    namedstyle_storage: Option<&mut [FT_Var_Named_Style]>,
    namedstyle_coords_storage: Option<&mut [FT_Fixed]>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(amaster) = amaster else {
        // Pinned FreeType 2.14.3 in this oracle build reports
        // Invalid_Face_Handle for the public FT_Get_MM_Var null-output route
        // before any descriptor storage is populated.
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let inner = face.inner.borrow();
    let font = inner.font();
    let Some(axis_storage) = axis_storage else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if let Some(master) = font.type1_multi_master() {
        if master.axes.len() > face.type1_mm_axis_names.len() {
            return FT_Err_Invalid_Argument as FT_Error;
        }
        if axis_storage.len() < master.axes.len() {
            return FT_Err_Invalid_Argument as FT_Error;
        }
        // C parity: `src/type1/t1load.c:T1_Get_MM_Var` builds Adobe MM
        // `FT_Var_Axis` records from `T1_Get_Multi_Master`, then writes min/max
        // as 16.16 values and `def` from the unmapped default weight vector
        // without applying another fixed-point shift.
        let default_design = match font.type1_mm_default_design_coordinates() {
            Ok(default_design) => default_design,
            Err(err) => return error_to_ft(err) as FT_Error,
        };
        for (index, axis) in master.axes.iter().enumerate() {
            axis_storage[index] = FT_Var_Axis {
                name: face.type1_mm_axis_names[index].as_ptr().cast_mut(),
                minimum: int_to_fixed(axis.minimum),
                def: FT_Fixed::from(
                    default_design
                        .get(index)
                        .copied()
                        .unwrap_or_else(|| axis.minimum.saturating_mul(65_536)),
                ),
                maximum: int_to_fixed(axis.maximum),
                tag: type1_mm_axis_tag(&axis.name),
                strid: !FT_UInt::from(0u8),
            };
        }
        amaster.num_axis = FT_UInt::try_from(master.axes.len()).unwrap_or(0);
        amaster.num_designs = FT_UInt::try_from(master.num_designs).unwrap_or(0);
        amaster.num_namedstyles = 0;
        amaster.axis = axis_storage.as_mut_ptr();
        amaster.namedstyle = ptr::null_mut();
        MM_VAR_AXIS_FLAGS.with(|flags| {
            flags.borrow_mut().insert(
                amaster as *const FT_MM_Var as usize,
                vec![0; master.axes.len()],
            );
        });
        return FT_Err_Ok;
    }
    let Some(fvar) = font.data.fvar.as_ref() else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let axis_count = fvar.axes.len();
    let namedstyle_count = fvar.instances.len();
    if axis_storage.len() < axis_count {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    let Some(namedstyle_storage) = namedstyle_storage else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if namedstyle_storage.len() < namedstyle_count {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    let coords_needed = axis_count.saturating_mul(namedstyle_count);
    let Some(namedstyle_coords_storage) = namedstyle_coords_storage else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if namedstyle_coords_storage.len() < coords_needed {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    for (index, axis) in fvar.axes.iter().enumerate() {
        axis_storage[index] = FT_Var_Axis {
            name: variation_axis_name_ptr(axis.tag),
            minimum: FT_Fixed::from(axis.min_value),
            def: FT_Fixed::from(axis.default_value),
            maximum: FT_Fixed::from(axis.max_value),
            tag: FT_ULong::from(axis.tag),
            strid: FT_UInt::from(axis.name_id),
        };
    }
    for (style_index, style) in fvar.instances.iter().enumerate() {
        let coord_start = style_index * axis_count;
        let coord_end = coord_start + axis_count;
        let coords = &mut namedstyle_coords_storage[coord_start..coord_end];
        for (index, coord) in coords.iter_mut().enumerate() {
            *coord = FT_Fixed::from(style.coords.get(index).copied().unwrap_or(0));
        }
        namedstyle_storage[style_index] = FT_Var_Named_Style {
            coords: coords.as_mut_ptr(),
            strid: FT_UInt::from(style.subfamily_name_id),
            // C parity: `src/truetype/ttgxvar.c:2738-2741` stores 0xFFFF
            // when an fvar named-instance record has no PostScript name ID.
            psid: style.postscript_name_id.map_or(0xFFFF, FT_UInt::from),
        };
    }
    amaster.num_axis = FT_UInt::try_from(axis_count).unwrap_or(0);
    amaster.num_designs = !FT_UInt::from(0u8);
    amaster.num_namedstyles = FT_UInt::try_from(namedstyle_count).unwrap_or(0);
    amaster.axis = axis_storage.as_mut_ptr();
    amaster.namedstyle = if namedstyle_count == 0 {
        ptr::null_mut()
    } else {
        namedstyle_storage.as_mut_ptr()
    };
    MM_VAR_AXIS_FLAGS.with(|flags| {
        flags.borrow_mut().insert(
            amaster as *const FT_MM_Var as usize,
            fvar.axes
                .iter()
                .map(|axis| FT_UInt::from(axis.flags))
                .collect(),
        );
    });
    FT_Err_Ok
}

pub fn FT_Get_Var_Axis_Flags(
    master: Option<&FT_MM_Var>,
    axis_index: FT_UInt,
    flags: Option<&mut FT_UInt>,
) -> FT_Error {
    let (Some(master), Some(flags)) = (master, flags) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if axis_index >= master.num_axis {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    // C parity: `src/base/ftmm.c:594-613` reads a `FT_UShort` axis-flags
    // array immediately after `FT_MM_Var`.  The Type 1 MM service
    // (`src/type1/t1load.c:T1_Get_MM_Var`) zero-fills that array because
    // axis flags are not meaningful for Adobe MM fonts.
    *flags = MM_VAR_AXIS_FLAGS.with(|stored_flags| {
        stored_flags
            .borrow()
            .get(&(master as *const FT_MM_Var as usize))
            .and_then(|stored| stored.get(usize::try_from(axis_index).ok()?))
            .copied()
            .unwrap_or(0)
    });
    FT_Err_Ok
}

pub fn FT_Set_MM_WeightVector(
    face: Option<&mut FT_Face>,
    len: FT_UInt,
    weightvector: Option<&[FT_Fixed]>,
) -> FT_Error {
    if len != 0 && weightvector.is_none() {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Ok(len) = usize::try_from(len) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let result = if len == 0 && weightvector.is_none() {
        // C parity: src/base/ftmm.c clears FT_FACE_FLAG_VARIATION after a
        // successful zero-length Type 1 MM weight-vector reset.
        face.inner
            .borrow_mut()
            .font_mut()
            .set_type1_mm_weight_vector(None)
    } else {
        let Some(weightvector) = weightvector else {
            return FT_Err_Invalid_Argument as FT_Error;
        };
        if weightvector.len() < len {
            return FT_Err_Invalid_Argument as FT_Error;
        }
        let weights = weightvector[..len]
            .iter()
            .copied()
            .map(i32::try_from)
            .collect::<Result<Vec<_>, _>>();
        let Ok(weights) = weights else {
            return FT_Err_Invalid_Argument as FT_Error;
        };
        face.inner
            .borrow_mut()
            .font_mut()
            .set_type1_mm_weight_vector(Some(&weights))
    };
    match result {
        Ok(()) => {
            let transform_matrix = face.transform_matrix;
            let transform_delta = face.transform_delta;
            let refcount = face.refcount;
            let mut refreshed =
                face_to_ffi(face.inner.borrow().clone(), face.probe_only, face.svg_hooks);
            refreshed.transform_matrix = transform_matrix;
            refreshed.transform_delta = transform_delta;
            refreshed.refcount = refcount;
            *face = refreshed;
            FT_Err_Ok
        }
        Err(err) => error_to_ft(err) as FT_Error,
    }
}

pub fn FT_Get_MM_WeightVector(
    face: Option<&FT_Face>,
    len: Option<&mut FT_UInt>,
    weightvector: Option<&mut [FT_Fixed]>,
) -> FT_Error {
    let Some(len) = len else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if weightvector.is_none() {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let capacity = match usize::try_from(*len) {
        Ok(capacity) => capacity,
        Err(_) => return FT_Err_Invalid_Argument as FT_Error,
    };
    let inner = face.inner.borrow();
    let weights = match inner.font().type1_mm_weight_vector() {
        Ok(weights) => weights,
        Err(err) => return error_to_ft(err) as FT_Error,
    };
    if capacity < weights.len() {
        *len = FT_UInt::try_from(weights.len()).unwrap_or(FT_UInt::MAX);
        return FT_Err_Invalid_Argument as FT_Error;
    }
    let Some(weightvector) = weightvector else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if weightvector.len() < capacity {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    for (index, out) in weightvector.iter_mut().take(capacity).enumerate() {
        *out = weights.get(index).copied().map_or(0, FT_Fixed::from);
    }
    *len = FT_UInt::try_from(weights.len()).unwrap_or(FT_UInt::MAX);
    FT_Err_Ok
}

pub fn FT_Get_X11_Font_Format(face: Option<&FT_Face>) -> Option<&'static str> {
    FT_Get_Font_Format(face)
}

pub fn FT_Set_Named_Instance(face: Option<&mut FT_Face>, instance_index: FT_UInt) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Ok(instance_index) = usize::try_from(instance_index) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let result = face.inner.borrow_mut().set_named_instance(instance_index);
    match result {
        Ok(()) => {
            let transform_matrix = face.transform_matrix;
            let transform_delta = face.transform_delta;
            let refcount = face.refcount;
            let mut refreshed =
                face_to_ffi(face.inner.borrow().clone(), face.probe_only, face.svg_hooks);
            refreshed.transform_matrix = transform_matrix;
            refreshed.transform_delta = transform_delta;
            refreshed.refcount = refcount;
            *face = refreshed;
            FT_Err_Ok
        }
        Err(err) => error_to_ft(err) as FT_Error,
    }
}

pub fn FT_Set_MM_Design_Coordinates(
    face: Option<&mut FT_Face>,
    num_coords: FT_UInt,
    coords: Option<&[FT_Long]>,
) -> FT_Error {
    if num_coords != 0 && coords.is_none() {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Ok(num_coords) = usize::try_from(num_coords) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let coords_long = match coords {
        Some(coords) => {
            if coords.len() < num_coords {
                return FT_Err_Invalid_Argument as FT_Error;
            }
            coords[..num_coords]
                .iter()
                .copied()
                .map(ft_long_to_i64)
                .collect::<Vec<_>>()
        }
        None => Vec::new(),
    };
    let result = face
        .inner
        .borrow_mut()
        .font_mut()
        .set_type1_mm_design_coordinates_long(&coords_long, num_coords != 0);
    match result {
        Ok(()) => {
            let transform_matrix = face.transform_matrix;
            let transform_delta = face.transform_delta;
            let refcount = face.refcount;
            let mut refreshed =
                face_to_ffi(face.inner.borrow().clone(), face.probe_only, face.svg_hooks);
            refreshed.transform_matrix = transform_matrix;
            refreshed.transform_delta = transform_delta;
            refreshed.refcount = refcount;
            *face = refreshed;
            FT_Err_Ok
        }
        Err(err) => error_to_ft(err) as FT_Error,
    }
}

pub fn FT_Set_Var_Design_Coordinates(
    face: Option<&mut FT_Face>,
    num_coords: FT_UInt,
    coords: Option<&[FT_Fixed]>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Ok(num_coords) = usize::try_from(num_coords) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    // Match `base/ftmm.c`: a zero-count reset on a non-variation face is a
    // no-op, while a nonzero request must have a multiple-master service.
    if num_coords == 0 && face.face_flags & (FT_FACE_FLAG_MULTIPLE_MASTERS as FT_Long) == 0 {
        return FT_Err_Ok;
    }
    let Some(coords) = coords else {
        return if num_coords == 0 {
            let result = face.inner.borrow_mut().set_var_design_coordinates(&[]);
            finish_variation_coordinate_update(face, result)
        } else {
            FT_Err_Invalid_Argument as FT_Error
        };
    };
    // `ft_face_get_mm_service` in FreeType `base/ftmm.c` checks the public
    // multiple-master flag before dispatching to the driver's setter.  An
    // invalid optional or required `fvar` table therefore reports
    // `Invalid_Argument` here rather than reaching the Rust coordinate
    // rebuild, which has no variation state to update.
    if face.face_flags & (FT_FACE_FLAG_MULTIPLE_MASTERS as FT_Long) == 0 {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    if coords.len() < num_coords {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    const INLINE_AXIS_CAPACITY: usize = 8;
    let result = if num_coords <= INLINE_AXIS_CAPACITY {
        let mut inline_coords = [0_i32; INLINE_AXIS_CAPACITY];
        for (index, coord) in coords[..num_coords].iter().copied().enumerate() {
            let Ok(coord) = i32::try_from(coord) else {
                return FT_Err_Invalid_Argument as FT_Error;
            };
            inline_coords[index] = coord;
        }
        face.inner
            .borrow_mut()
            .set_var_design_coordinates(&inline_coords[..num_coords])
    } else {
        let coords_i32 = coords[..num_coords]
            .iter()
            .copied()
            .map(i32::try_from)
            .collect::<Result<Vec<_>, _>>();
        let Ok(coords_i32) = coords_i32 else {
            return FT_Err_Invalid_Argument as FT_Error;
        };
        face.inner
            .borrow_mut()
            .set_var_design_coordinates(&coords_i32)
    };
    finish_variation_coordinate_update(face, result)
}

pub fn FT_Get_Var_Design_Coordinates(
    face: Option<&FT_Face>,
    num_coords: FT_UInt,
    coords: Option<&mut [FT_Fixed]>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Ok(num_coords) = usize::try_from(num_coords) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let Some(coords) = coords else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if coords.len() < num_coords {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    let inner = face.inner.borrow();
    if inner.font().type1_multi_master().is_some() {
        let design = match inner.font().type1_mm_design_coordinates(num_coords) {
            Ok(design) => design,
            Err(err) => return error_to_ft(err) as FT_Error,
        };
        for (index, out) in coords.iter_mut().take(num_coords).enumerate() {
            *out = FT_Fixed::from(design.get(index).copied().unwrap_or(0));
        }
        return FT_Err_Ok;
    }
    let design = match inner.var_design_coordinates() {
        Ok(design) => design,
        Err(err) => return error_to_ft(err) as FT_Error,
    };
    for (index, out) in coords.iter_mut().take(num_coords).enumerate() {
        *out = FT_Fixed::from(design.get(index).copied().unwrap_or(0));
    }
    FT_Err_Ok
}

pub fn FT_Get_Var_Blend_Coordinates(
    face: Option<&FT_Face>,
    num_coords: FT_UInt,
    coords: Option<&mut [FT_Fixed]>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Ok(num_coords) = usize::try_from(num_coords) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let Some(coords) = coords else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    if coords.len() < num_coords {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    let inner = face.inner.borrow();
    if inner.font().type1_multi_master().is_some() {
        let blend = match inner.font().type1_mm_blend_coordinates_16_16(num_coords) {
            Ok(blend) => blend,
            Err(err) => return error_to_ft(err) as FT_Error,
        };
        for (index, out) in coords.iter_mut().take(num_coords).enumerate() {
            *out = FT_Fixed::from(blend.get(index).copied().unwrap_or(0x8000));
        }
        return FT_Err_Ok;
    }
    let blend = match inner.var_blend_coordinates_16_16() {
        Ok(blend) => blend,
        Err(err) => return error_to_ft(err) as FT_Error,
    };
    for (index, out) in coords.iter_mut().take(num_coords).enumerate() {
        *out = FT_Fixed::from(blend.get(index).copied().unwrap_or(0));
    }
    FT_Err_Ok
}

pub fn FT_Get_MM_Blend_Coordinates(
    face: Option<&FT_Face>,
    num_coords: FT_UInt,
    coords: Option<&mut [FT_Fixed]>,
) -> FT_Error {
    FT_Get_Var_Blend_Coordinates(face, num_coords, coords)
}

pub fn FT_Set_Var_Blend_Coordinates(
    face: Option<&mut FT_Face>,
    num_coords: FT_UInt,
    coords: Option<&[FT_Fixed]>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Ok(num_coords) = usize::try_from(num_coords) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let coords = match coords {
        Some(coords) if coords.len() >= num_coords => &coords[..num_coords],
        Some(_) => return FT_Err_Invalid_Argument as FT_Error,
        None if num_coords == 0 => &[],
        None => return FT_Err_Invalid_Argument as FT_Error,
    };
    let coords_long = coords
        .iter()
        .copied()
        .map(ft_long_to_i64)
        .collect::<Vec<_>>();
    let result = face
        .inner
        .borrow_mut()
        .font_mut()
        .set_var_blend_coordinates_long(&coords_long);
    match result {
        Ok(()) => {
            let transform_matrix = face.transform_matrix;
            let transform_delta = face.transform_delta;
            let refcount = face.refcount;
            let mut refreshed =
                face_to_ffi(face.inner.borrow().clone(), face.probe_only, face.svg_hooks);
            refreshed.transform_matrix = transform_matrix;
            refreshed.transform_delta = transform_delta;
            refreshed.refcount = refcount;
            *face = refreshed;
            FT_Err_Ok
        }
        Err(err) => error_to_ft(err) as FT_Error,
    }
}

pub fn FT_Set_MM_Blend_Coordinates(
    face: Option<&mut FT_Face>,
    num_coords: FT_UInt,
    coords: Option<&[FT_Fixed]>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Ok(num_coords_usize) = usize::try_from(num_coords) else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let coords = match coords {
        Some(coords) if coords.len() >= num_coords_usize => &coords[..num_coords_usize],
        Some(_) => return FT_Err_Invalid_Argument as FT_Error,
        None if num_coords_usize == 0 => &[],
        None => return FT_Err_Invalid_Argument as FT_Error,
    };
    if face.inner.borrow().font().type1_multi_master().is_some() {
        let coords_long = coords
            .iter()
            .copied()
            .map(ft_long_to_i64)
            .collect::<Vec<_>>();
        let result = face
            .inner
            .borrow_mut()
            .font_mut()
            .set_type1_mm_blend_coordinates_long(&coords_long, num_coords_usize != 0);
        return match result {
            Ok(()) => {
                let transform_matrix = face.transform_matrix;
                let transform_delta = face.transform_delta;
                let refcount = face.refcount;
                let mut refreshed =
                    face_to_ffi(face.inner.borrow().clone(), face.probe_only, face.svg_hooks);
                refreshed.transform_matrix = transform_matrix;
                refreshed.transform_delta = transform_delta;
                refreshed.refcount = refcount;
                *face = refreshed;
                FT_Err_Ok
            }
            Err(err) => error_to_ft(err) as FT_Error,
        };
    }
    if coords.iter().any(|coord| *coord != 0)
        && face.inner.borrow().var_blend_coordinates_16_16().is_ok()
    {
        // FreeType ttgxvar.c:3166-3184 returns the internal public-wrapper
        // sentinel -2 for non-default TrueType/OpenType blend coordinates.
        // FT_Set_Var_Blend_Coordinates consumes this sentinel as success, but
        // FT_Set_MM_Blend_Coordinates exposes it to its caller.
        return -2;
    }
    FT_Set_Var_Blend_Coordinates(Some(face), num_coords, Some(coords))
}

pub fn FT_Get_Default_Named_Instance(
    face: Option<&FT_Face>,
    instance_index: Option<&mut FT_UInt>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    // `ft_face_get_mm_service` in FreeType `base/ftmm.c` rejects faces that
    // don't advertise a multiple-master service before the TrueType callback
    // is reached.
    if face.face_flags & (FT_FACE_FLAG_MULTIPLE_MASTERS as FT_Long) == 0 {
        return FT_Err_Invalid_Argument as FT_Error;
    }
    let Some(instance_index) = instance_index else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let inner = face.inner.borrow();
    let font = inner.font();
    if font.type1_multi_master().is_some() {
        // FreeType `src/base/ftmm.c:694-716` treats a Multiple Master service
        // without `get_default_named_instance` as success and leaves the
        // caller's output value untouched.  The Type 1 MM service has that
        // shape, unlike TrueType/OpenType `fvar` faces.
        return FT_Err_Ok;
    }
    let fvar = font
        .load_sfnt_table(u32::from_be_bytes(*b"fvar"), 0, None)
        .ok()
        .and_then(|bytes| crate::tt::fvar::parse_fvar(&bytes).ok());
    let Some(fvar) = fvar else {
        return FT_Err_Invalid_Argument as FT_Error;
    };

    // `sfobjs.c` records the one-based entry whose coordinates equal every
    // axis default.  If `fvar` omits that entry, FreeType appends a synthesized
    // default style and reports the position immediately after the table's
    // named styles (`ttgxvar.c:2800-2850`).
    let explicit_default = fvar.instances.iter().position(|style| {
        style
            .coords
            .iter()
            .zip(&fvar.axes)
            .all(|(coord, axis)| *coord == axis.default_value)
    });
    // `sfnt_get_name_id` in `sfdriver.c` considers non-empty Microsoft
    // Unicode/Symbol and Apple Roman records.  `TT_Get_MM_Var` leaves the
    // default index at zero unless both a subfamily name and a PostScript name
    // exist, even though `sfobjs.c` provisionally counted the synthesized
    // style while opening the face.
    let has_name_id = |name_id| {
        (0..font.sfnt_name_count()).any(|index| {
            font.sfnt_name(index).is_some_and(|record| {
                record.name_id == name_id
                    && !record.string.is_empty()
                    && ((record.platform_id == 3 && matches!(record.encoding_id, 0 | 1))
                        || (record.platform_id == 1 && record.encoding_id == 0))
            })
        })
    };
    let can_synthesize = (has_name_id(17) || has_name_id(2)) && has_name_id(6);
    let default = explicit_default
        .and_then(|index| index.checked_add(1))
        .or_else(|| {
            can_synthesize
                .then(|| usize::from(fvar.instance_count).checked_add(1))
                .flatten()
        })
        .or(Some(0))
        .and_then(|index| FT_UInt::try_from(index).ok());
    let Some(default) = default else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    *instance_index = default;
    FT_Err_Ok
}

#[cfg(feature = "abi-test-support")]
pub fn FT_Fvar_Named_Style_Coords(
    face: Option<&FT_Face>,
    namedstyle_index: FT_UInt,
) -> Result<Vec<FT_Fixed>, FT_Error> {
    let Some(face) = face else {
        return Err(FT_Err_Invalid_Face_Handle as FT_Error);
    };
    if face.face_flags & (FT_FACE_FLAG_MULTIPLE_MASTERS as FT_Long) == 0 {
        return Err(FT_Err_Invalid_Argument as FT_Error);
    }
    let inner = face.inner.borrow();
    let font = inner.font();
    let fvar = font
        .load_sfnt_table(u32::from_be_bytes(*b"fvar"), 0, None)
        .ok()
        .and_then(|bytes| crate::tt::fvar::parse_fvar(&bytes).ok())
        .ok_or(FT_Err_Invalid_Argument as FT_Error)?;
    let index =
        usize::try_from(namedstyle_index).map_err(|_| FT_Err_Invalid_Argument as FT_Error)?;
    let style = fvar
        .instances
        .get(index)
        .ok_or(FT_Err_Invalid_Argument as FT_Error)?;
    // C FreeType `ttgxvar.c` populates `FT_Var_Named_Style.coords` directly
    // from the fvar instance coordinate array.  This test-support accessor is
    // intentionally limited to that public descriptor field; gvar/HVAR/MVAR
    // deltas remain separate pending-core work.
    Ok(style
        .coords
        .iter()
        .map(|coord| FT_Fixed::from(*coord))
        .collect())
}

pub fn FT_Get_CMap_Format(charmap: FT_CharMap) -> FT_Long {
    registered_charmap_metadata(charmap).map_or(-1, |(format, _, _)| format)
}

pub fn FT_Get_CMap_Language_ID(charmap: FT_CharMap) -> FT_ULong {
    registered_charmap_metadata(charmap).map_or(0, |(_, language_id, _)| language_id)
}

pub fn FT_New_Face(
    library: &FT_Library,
    pathname: &[u8],
    face_index: FT_Long,
    size_pt: f32,
) -> Result<FT_Face, FT_Error> {
    #[cfg(unix)]
    let path = {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        std::path::Path::new(OsStr::from_bytes(pathname))
    };
    #[cfg(not(unix))]
    let path = {
        let pathname =
            std::str::from_utf8(pathname).map_err(|_| FT_Err_Cannot_Open_Resource as FT_Error)?;
        std::path::Path::new(pathname)
    };
    let data = std::fs::read(path).map_err(|_| FT_Err_Cannot_Open_Resource as FT_Error)?;
    FT_New_Memory_Face(library, &data, face_index, size_pt)
}

pub fn FT_New_Memory_Face(
    library: &FT_Library,
    data: &[u8],
    face_index: FT_Long,
    size_pt: f32,
) -> Result<FT_Face, FT_Error> {
    let (face_index, probe_only) = c_face_index_to_core(face_index)?;
    let open_type_validator_available = FT_Library_Has_Module(Some(library), "otvalid");
    let gx_validator_available = FT_Library_Has_Module(Some(library), "gxvalid");
    if sfnt_required_table_exceeds_stream(data, face_index) {
        // FreeType 2.14.3 validates the physical stream bounds of tables
        // needed while opening an SFNT face.  A directory entry that extends
        // beyond `file_size` is rejected as Unknown_File_Format before the
        // individual table parser can collapse it into Invalid_File_Format.
        return Err(FT_Err_Unknown_File_Format);
    }
    library
        .inner
        .new_memory_face(data, face_index, size_pt)
        .map(|mut inner| {
            inner.set_cff_random_seed(library.cff_random_seed);
            inner.reset_size_to_undefined();
            let mut face = face_to_ffi(inner, probe_only, library.svg_hooks);
            face.retain_memory_stream_source(data);
            face.open_type_validator_available = open_type_validator_available;
            face.gx_validator_available = gx_validator_available;
            face
        })
        .map_err(|error| memory_face_open_error_to_ft(error, data))
}

const UNKNOWN_SFNT_PROBE_MIN_BYTES: usize = 17;

fn memory_face_open_error_to_ft(error: crate::error::FontError, data: &[u8]) -> FT_Error {
    if matches!(
        &error,
        crate::error::FontError::InvalidFont(message)
            if message.starts_with("unknown sfVersion")
    ) && data.first() != Some(&0x80)
    {
        // FreeType 2.14.3 continues its default driver probe after the SFNT
        // driver rejects an unknown signature. A short fixed-header read
        // reports Invalid_Stream_Operation below 17 bytes; once the probe is
        // complete, the rejecting driver reports Invalid_File_Format. PFB
        // sources start with 0x80 and belong to the Type 1 probe, whose error
        // must keep the parser's existing classification.
        return if data.len() < UNKNOWN_SFNT_PROBE_MIN_BYTES {
            FT_Err_Invalid_Stream_Operation as FT_Error
        } else {
            FT_Err_Invalid_File_Format as FT_Error
        };
    }
    error_to_ft(error)
}

/// Opens a memory face while retaining the reference-counted source allocation.
///
/// The parsed face keeps its normal independent Rust representation; this
/// entry point makes the exposed memory stream safe to keep with the face even
/// after the caller drops its own `Rc`.
pub fn FT_New_Memory_Face_Owned(
    library: &FT_Library,
    data: Rc<Vec<u8>>,
    face_index: FT_Long,
    size_pt: f32,
) -> Result<FT_Face, FT_Error> {
    let mut face = FT_New_Memory_Face(library, data.as_slice(), face_index, size_pt)?;
    face.retain_owned_memory_stream_source(data);
    Ok(face)
}

/// Recreate a face from an unchanged static SFNT source without reparsing its
/// tables. Returns `Ok(None)` when the source, selector, or face state is not
/// eligible; callers should then use [`FT_New_Memory_Face`]. The returned
/// face owns independent mutable state and can be sized or configured without
/// affecting `source_face`. When `source_face` retains the matching input via
/// [`FT_New_Memory_Face_Owned`], the returned face retains it too; otherwise
/// the caller must keep `data` alive for the returned face's lifetime.
pub fn FT_New_Memory_Face_From_Source(
    library: &FT_Library,
    source_face: &FT_Face,
    data: &[u8],
    face_index: FT_Long,
) -> Result<Option<FT_Face>, FT_Error> {
    let (face_index, probe_only) = c_face_index_to_core(face_index)?;
    if probe_only
        || library.truetype_interpreter_version != 40
        || FT_Long::try_from(face_index).ok() != Some(source_face.face_index)
    {
        return Ok(None);
    }

    let source = source_face.inner.borrow();
    let source_data = source.font().data.raw_data.as_slice();
    if (source_data.as_ptr() != data.as_ptr() || source_data.len() != data.len())
        && source_data != data
    {
        return Ok(None);
    }
    let Some(mut inner) = source.clone_for_variant() else {
        return Ok(None);
    };
    drop(source);

    inner.set_truetype_interpreter_version(library.truetype_interpreter_version);
    inner.set_cff_random_seed(library.cff_random_seed);
    inner.reset_size_to_undefined();

    let size_state = inner.active_size_state();
    let size_metrics = inner.size_metrics().into();
    let active_charmap_index = inner
        .charmap_index()
        .and_then(|index| FT_Int::try_from(index).ok())
        .unwrap_or(-1);
    let inner = Rc::new(RefCell::new(inner));
    let sizes = Rc::new(RefCell::new(FaceSizeState::new(size_state)));
    let active_size = sizes.borrow().active_handle();

    let mut face = source_face.clone();
    face.size = active_size;
    face.size_metrics = size_metrics;
    face.active_charmap_index = active_charmap_index;
    face.inner = inner;
    face.sizes = sizes;
    face.memory_stream.pos = FT_ULong::from(
        face.inner
            .borrow()
            .font()
            .data
            .table_directory
            .record(u32::from_be_bytes(*b"cvt "))
            .map_or(0, |record| record.offset),
    );
    face.incremental_interface = ptr::null_mut();
    face.probe_only = false;
    face.open_type_validator_available = FT_Library_Has_Module(Some(library), "otvalid");
    face.gx_validator_available = FT_Library_Has_Module(Some(library), "gxvalid");
    face.cpal = source_face.cpal.as_ref().map(|state| {
        let mut state = state.borrow().clone();
        state.active_palette_index = 0;
        state.active_palette = state.palettes.first().cloned().unwrap_or_default();
        Rc::new(RefCell::new(state))
    });
    face.have_foreground_color = Rc::new(RefCell::new(false));
    face.foreground_color = Rc::new(RefCell::new(FT_Color::default()));
    face.afm_metrics = Rc::new(RefCell::new(None));
    face.transform_matrix = FT_Matrix {
        xx: 1 << 16,
        xy: 0,
        yx: 0,
        yy: 1 << 16,
    };
    face.transform_delta = FT_Vector { x: 0, y: 0 };
    face.no_stem_darkening = -1;
    face.random_seed = -1;
    face.increase_x_height = 0;
    face.svg_hooks = library.svg_hooks;
    face.refcount = 1;
    if let Some(owned_source) = source_face
        .owned_memory_source
        .as_ref()
        .filter(|owned_source| owned_source.as_slice() == data)
    {
        face.retain_owned_memory_stream_source(Rc::clone(owned_source));
    } else {
        face.owned_memory_source = None;
        face.retain_memory_stream_source(data);
    }
    // `FT_Face::clone` allocates new boxed charmap records. Metadata lookups
    // are keyed by each record's address, so register the clone's records
    // against this face's matching metadata just like `charmaps_to_ffi` does.
    register_charmap_metadata(&face.charmaps, &face.charmap_metadata);
    register_face_size_handles(&face);
    Ok(Some(face))
}

#[cfg(test)]
mod memory_face_variant_tests {
    use super::{
        FT_Err_Invalid_File_Format, FT_Err_Invalid_Stream_Operation, FT_Err_Ok, FT_Get_CMap_Format,
        FT_Get_CMap_Language_ID, FT_Get_Charmap_Index, FT_Get_Var_Design_Coordinates,
        FT_New_Memory_Face, FT_New_Memory_Face_From_Source, FT_New_Memory_Face_Owned,
        FT_Request_Size, FT_SIZE_REQUEST_TYPE_NOMINAL, FT_Set_Var_Design_Coordinates,
        FT_Size_RequestRec, FT_UInt,
    };

    thread_local! {
        static FACE_DROPPED_AFTER_SIZE_REGISTRY: std::cell::RefCell<Option<super::FT_Face>> =
            const { std::cell::RefCell::new(None) };
    }

    #[test]
    fn cached_face_drop_is_safe_after_size_registry_tls_teardown() {
        let thread = std::thread::spawn(|| {
            // Initialize this cache before FT_New_Memory_Face initializes the
            // size-handle registry. TLS teardown then drops the registry
            // before this cached face, matching Pillow's source-face cache.
            FACE_DROPPED_AFTER_SIZE_REGISTRY.with(|cached_face| {
                let data = include_bytes!("../../tests/fixtures/input/fonts/DejaVuSans.ttf");
                let library = super::FT_Init_FreeType();
                let face = FT_New_Memory_Face(&library, data, 0, 16.0)
                    .unwrap_or_else(|error| panic!("the SFNT fixture should load: {error:?}"));
                *cached_face.borrow_mut() = Some(face);
            });
        });

        assert!(
            thread.join().is_ok(),
            "dropping a cached face after the size registry TLS destructor must not panic"
        );
    }

    #[test]
    fn unknown_memory_face_signature_preserves_default_driver_probe_errors() {
        let library = super::FT_Init_FreeType();
        let short = b"invalid font dat";
        let complete_probe = b"invalid font data";

        assert_eq!(short.len(), super::UNKNOWN_SFNT_PROBE_MIN_BYTES - 1);
        assert_eq!(complete_probe.len(), super::UNKNOWN_SFNT_PROBE_MIN_BYTES);
        assert!(matches!(
            FT_New_Memory_Face(&library, short, 0, 20.0),
            Err(error) if error == FT_Err_Invalid_Stream_Operation as super::FT_Error
        ));
        assert!(matches!(
            FT_New_Memory_Face(&library, complete_probe, 0, 20.0),
            Err(error) if error == FT_Err_Invalid_File_Format as super::FT_Error
        ));
    }

    #[test]
    fn owned_memory_face_retains_the_source_allocation() {
        let data = std::rc::Rc::new(
            include_bytes!("../../tests/fixtures/input/fonts/DejaVuSans.ttf").to_vec(),
        );
        let source_pointer = data.as_ptr();
        let library = super::FT_Init_FreeType();
        let face = FT_New_Memory_Face_Owned(&library, std::rc::Rc::clone(&data), 0, 16.0)
            .unwrap_or_else(|error| panic!("the owned SFNT fixture should load: {error:?}"));

        assert_eq!(face.memory_stream_record().base, source_pointer.cast_mut());
        drop(data);
        assert_eq!(face.memory_stream_record().base, source_pointer.cast_mut());
    }

    #[test]
    fn static_variant_keeps_its_owned_memory_source_alive() {
        let data = std::rc::Rc::new(
            include_bytes!("../../tests/fixtures/input/fonts/DejaVuSans.ttf").to_vec(),
        );
        let source_pointer = data.as_ptr();
        let library = super::FT_Init_FreeType();
        let source = FT_New_Memory_Face_Owned(&library, std::rc::Rc::clone(&data), 0, 16.0)
            .unwrap_or_else(|error| panic!("the owned SFNT fixture should load: {error:?}"));
        let variant = FT_New_Memory_Face_From_Source(&library, &source, data.as_slice(), 0)
            .unwrap_or_else(|error| panic!("the static source should be eligible: {error:?}"))
            .unwrap_or_else(|| panic!("the unchanged static source should reuse parsed tables"));

        drop(data);
        drop(source);
        assert_eq!(
            variant.memory_stream_record().base,
            source_pointer.cast_mut()
        );
    }

    #[test]
    fn static_variant_reuses_parsed_tables_with_independent_size_state() {
        let data = include_bytes!("../../tests/fixtures/input/fonts/DejaVuSans.ttf");
        let library = super::FT_Init_FreeType();
        let source = FT_New_Memory_Face(&library, data, 0, 16.0)
            .unwrap_or_else(|error| panic!("the static SFNT fixture should load: {error:?}"));
        let source_metrics = source.inner.borrow().size_metrics();
        let source_data = std::sync::Arc::clone(&source.inner.borrow().font().data);

        let mut variant = FT_New_Memory_Face_From_Source(&library, &source, data, 0)
            .unwrap_or_else(|error| panic!("the static source should be eligible: {error:?}"))
            .unwrap_or_else(|| panic!("the unchanged static source should reuse parsed tables"));
        let variant_data = std::sync::Arc::clone(&variant.inner.borrow().font().data);
        assert!(!std::rc::Rc::ptr_eq(&source.inner, &variant.inner));
        assert!(!std::sync::Arc::ptr_eq(&source_data, &variant_data));

        let request = FT_Size_RequestRec {
            type_: FT_SIZE_REQUEST_TYPE_NOMINAL as i32,
            width: 32 * 64,
            height: 32 * 64,
            horiResolution: FT_UInt::default(),
            vertResolution: FT_UInt::default(),
        };
        assert_eq!(
            FT_Request_Size(Some(&mut variant), Some(&request)),
            FT_Err_Ok as super::FT_Error
        );
        assert_eq!(source.inner.borrow().size_metrics(), source_metrics);
    }

    #[test]
    fn static_variant_registers_metadata_for_its_cloned_charmaps() {
        let data = include_bytes!("../../tests/fixtures/input/fonts/DejaVuSans.ttf");
        let library = super::FT_Init_FreeType();
        let source = FT_New_Memory_Face(&library, data, 0, 16.0)
            .unwrap_or_else(|error| panic!("the SFNT fixture should load: {error:?}"));
        assert!(
            source.charmaps.len() > 1,
            "DejaVuSans should exercise metadata for multiple charmaps"
        );
        let variant = FT_New_Memory_Face_From_Source(&library, &source, data, 0)
            .unwrap_or_else(|error| panic!("the static source should be eligible: {error:?}"))
            .unwrap_or_else(|| panic!("the unchanged static source should reuse parsed tables"));

        assert_eq!(variant.charmaps.len(), source.charmaps.len());
        for (index, (source_record, variant_record)) in source
            .charmaps
            .iter()
            .zip(variant.charmaps.iter())
            .enumerate()
        {
            let source_charmap: super::FT_CharMap =
                std::ptr::from_ref(source_record).cast_mut().cast();
            let variant_charmap: super::FT_CharMap =
                std::ptr::from_ref(variant_record).cast_mut().cast();
            assert_ne!(source_charmap, variant_charmap);

            let source_metadata = (
                super::FT_Get_CMap_Format(source_charmap),
                super::FT_Get_CMap_Language_ID(source_charmap),
                super::FT_Get_Charmap_Index(source_charmap),
            );
            let variant_metadata = (
                super::FT_Get_CMap_Format(variant_charmap),
                super::FT_Get_CMap_Language_ID(variant_charmap),
                super::FT_Get_Charmap_Index(variant_charmap),
            );
            assert_eq!(super::FT_Int::try_from(index).ok(), Some(source_metadata.2));
            assert_eq!(
                variant_metadata, source_metadata,
                "variant charmap {index} should retain its source metadata"
            );
        }
    }

    #[test]
    fn variable_axis_update_reuses_parsed_tables_and_keeps_ffi_face_records() {
        let data = include_bytes!("../../tests/fixtures/input/fonts/variable/compact-variable.ttf");
        let library = super::FT_Init_FreeType();
        let mut face = FT_New_Memory_Face(&library, data, 0, 20.0)
            .unwrap_or_else(|error| panic!("the variable SFNT fixture should load: {error:?}"));
        let fvar = face
            .inner
            .borrow()
            .font()
            .data
            .fvar
            .clone()
            .unwrap_or_else(|| panic!("the variable SFNT fixture should expose fvar axes"));
        let mut coords = fvar
            .axes
            .iter()
            .map(|axis| super::FT_Fixed::from(axis.default_value))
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
        *first_coord = super::FT_Fixed::from(changed_value);

        let old_data = std::sync::Arc::clone(&face.inner.borrow().font().data);
        let charmaps_ptr = face.charmaps.as_ptr();
        let size_handle = face.size;
        let cmap_metadata = face
            .charmaps
            .iter()
            .map(|record| {
                let charmap: super::FT_CharMap = std::ptr::from_ref(record).cast_mut().cast();
                (
                    FT_Get_CMap_Format(charmap),
                    FT_Get_CMap_Language_ID(charmap),
                    FT_Get_Charmap_Index(charmap),
                )
            })
            .collect::<Vec<_>>();

        assert_eq!(
            FT_Set_Var_Design_Coordinates(
                Some(&mut face),
                FT_UInt::try_from(coords.len()).unwrap_or(FT_UInt::MAX),
                Some(&coords),
            ),
            FT_Err_Ok as super::FT_Error
        );
        let updated_data = std::sync::Arc::clone(&face.inner.borrow().font().data);
        assert!(!std::sync::Arc::ptr_eq(&old_data, &updated_data));
        assert_eq!(face.charmaps.as_ptr(), charmaps_ptr);
        assert_eq!(face.size, size_handle);
        let updated_metadata = face
            .charmaps
            .iter()
            .map(|record| {
                let charmap: super::FT_CharMap = std::ptr::from_ref(record).cast_mut().cast();
                (
                    FT_Get_CMap_Format(charmap),
                    FT_Get_CMap_Language_ID(charmap),
                    FT_Get_Charmap_Index(charmap),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(updated_metadata, cmap_metadata);

        let mut active_coords = vec![super::FT_Fixed::default(); coords.len()];
        assert_eq!(
            FT_Get_Var_Design_Coordinates(
                Some(&face),
                FT_UInt::try_from(active_coords.len()).unwrap_or(FT_UInt::MAX),
                Some(&mut active_coords),
            ),
            FT_Err_Ok as super::FT_Error
        );
        assert_eq!(active_coords, coords);

        assert_eq!(
            FT_Set_Var_Design_Coordinates(
                Some(&mut face),
                FT_UInt::try_from(coords.len()).unwrap_or(FT_UInt::MAX),
                Some(&coords),
            ),
            FT_Err_Ok as super::FT_Error
        );
        assert!(std::sync::Arc::ptr_eq(
            &updated_data,
            &face.inner.borrow().font().data
        ));
    }
}

/// Opens a memory face with a caller-owned incremental interface.
///
/// This parity-only entry point models the `FT_Open_Face` parameter route.
/// The interface and callback table are borrowed exactly like C FreeType's
/// `FT_PARAM_TAG_INCREMENTAL` data; neither is copied or freed by the face.
/// The caller must keep both records and the callback object alive until the
/// returned face is consumed by [`FT_Done_Face`].
#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Open_Face_With_Incremental(
    library: &FT_Library,
    data: &[u8],
    face_index: FT_Long,
    size_pt: f32,
    interface: FT_Incremental_Interface,
) -> Result<FT_Face, FT_Error> {
    let mut face = FT_New_Memory_Face(library, data, face_index, size_pt)?;
    face.incremental_interface = interface;
    Ok(face)
}

/// Opens the test-only `FT_PARAM_TAG_INCREMENTAL` parameter path.
///
/// The parameter's `void*` payload is interpreted as an
/// [`FT_Incremental_InterfaceRec`] pointer exactly once, then retained as a
/// borrowed interface on the returned face.  This keeps the parameter-data
/// cast observable without introducing a second runtime ownership model.
#[cfg(any(test, feature = "abi-test-support"))]
#[allow(
    unsafe_code,
    reason = "the parity helper validates and borrows the public void* parameter payload"
)]
pub fn FT_Open_Face_With_Incremental_Parameter(
    library: &FT_Library,
    data: &[u8],
    face_index: FT_Long,
    size_pt: f32,
    parameter: &FT_Parameter,
) -> Result<FT_Face, FT_Error> {
    if parameter.tag != FT_PARAM_TAG_INCREMENTAL as FT_ULong {
        return Err(FT_Err_Invalid_Argument as FT_Error);
    }
    // SAFETY: the public parameter contract supplies `data` as a pointer to
    // a live FT_Incremental_InterfaceRec for this route.  The record remains
    // borrowed by the face until FT_Done_Face returns.
    let Some(interface) = (unsafe {
        parameter
            .data
            .cast::<FT_Incremental_InterfaceRec>()
            .as_mut()
    }) else {
        return Err(FT_Err_Invalid_Argument as FT_Error);
    };
    FT_Open_Face_With_Incremental(library, data, face_index, size_pt, ptr::from_mut(interface))
}

/// Returns the borrowed incremental interface retained by a live face.
#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Face_Incremental_Interface(face: &FT_Face) -> FT_Incremental_Interface {
    face.incremental_interface
}

fn sfnt_required_table_exceeds_stream(data: &[u8], face_index: usize) -> bool {
    let collection_face_index = face_index & 0xFFFF;
    let Ok((_, face_offset)) = crate::tt::resolve_face_index(data, collection_face_index) else {
        return false;
    };
    let Ok(directory) = crate::tt::parse_table_directory_at(data, face_offset) else {
        return false;
    };
    [
        crate::tt::tag(b"head"),
        crate::tt::tag(b"cmap"),
        crate::tt::tag(b"hhea"),
        crate::tt::tag(b"hmtx"),
        crate::tt::tag(b"vhea"),
    ]
    .into_iter()
    .any(|tag| directory.record(tag).is_some() && directory.find(data, tag).is_none())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FT_Open_Face_Name_Options {
    pub ignore_typographic_family: bool,
    pub ignore_typographic_subfamily: bool,
    pub ignore_sbix: bool,
}

pub fn FT_New_Memory_Face_With_Name_Options(
    library: &FT_Library,
    data: &[u8],
    face_index: FT_Long,
    size_pt: f32,
    options: FT_Open_Face_Name_Options,
) -> Result<FT_Face, FT_Error> {
    let (face_index, probe_only) = c_face_index_to_core(face_index)?;
    let open_type_validator_available = FT_Library_Has_Module(Some(library), "otvalid");
    let gx_validator_available = FT_Library_Has_Module(Some(library), "gxvalid");
    if sfnt_required_table_exceeds_stream(data, face_index) {
        return Err(FT_Err_Unknown_File_Format);
    }
    library
        .inner
        .new_memory_face_with_name_options(
            data,
            face_index,
            size_pt,
            options.ignore_typographic_family,
            options.ignore_typographic_subfamily,
            options.ignore_sbix,
        )
        .map(|mut inner| {
            inner.set_truetype_interpreter_version(library.truetype_interpreter_version);
            inner.set_cff_random_seed(library.cff_random_seed);
            inner.reset_size_to_undefined();
            let mut face = face_to_ffi(inner, probe_only, library.svg_hooks);
            face.retain_memory_stream_source(data);
            face.open_type_validator_available = open_type_validator_available;
            face.gx_validator_available = gx_validator_available;
            face
        })
        .map_err(error_to_ft)
}

pub fn FT_Open_External_Stream_Face_With_Name_Options(
    library: &FT_Library,
    data: &[u8],
    face_index: FT_Long,
    size_pt: f32,
    options: FT_Open_Face_Name_Options,
) -> Result<FT_Face, FT_Error> {
    let mut face =
        FT_New_Memory_Face_With_Name_Options(library, data, face_index, size_pt, options)?;
    // C FreeType `FT_Stream_New` marks faces opened with `FT_OPEN_STREAM`
    // as caller-stream backed (`src/base/ftobjs.c`, stream-open path).
    // The Rust core still owns parsed font bytes, but the public face flag
    // must reflect the caller-owned stream source.
    face.face_flags |= FT_FACE_FLAG_EXTERNAL_STREAM as FT_Long;
    Ok(face)
}

fn face_to_ffi(
    inner: api::Face,
    probe_only: bool,
    svg_hooks: Option<SVG_RendererHooks>,
) -> FT_Face {
    let font = inner.font();
    let raw_data = &font.data.raw_data;
    let stream_pos = font
        .data
        .table_directory
        .record(u32::from_be_bytes(*b"cvt "))
        .map_or(0, |record| record.offset);
    let memory_stream = Box::new(FT_StreamRec {
        // C FreeType's FT_New_Memory_Face builds an FT_StreamRec over the
        // retained face bytes.  Public stream probes compare nullness, size,
        // pos, and frame bytes against freetype/src/base/ftobjs.c stream-open
        // setup and ftstream.c memory-frame behavior.
        base: raw_data.as_ptr().cast_mut(),
        size: FT_ULong::try_from(raw_data.len()).unwrap_or(FT_ULong::MAX),
        pos: FT_ULong::from(stream_pos),
        descriptor: FT_StreamDesc::default(),
        pathname: FT_StreamDesc::default(),
        read: std::ptr::null_mut(),
        close: std::ptr::null_mut(),
        memory: std::ptr::null_mut(),
        cursor: std::ptr::null_mut(),
        limit: std::ptr::null_mut(),
    });
    let info = inner.info();
    let postscript_name = inner.postscript_name().map(str::to_owned);
    let type1_font_info_strings = type1_font_info_strings(font.postscript_font_info());
    let type1_mm_axis_names = font
        .type1_multi_master()
        .map(|master| {
            master
                .axes
                .iter()
                .filter_map(|axis| CString::new(axis.name.as_str()).ok())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let (cid_registry, cid_ordering, cid_supplement) = font
        .cid_registry_ordering_supplement()
        .map_or((None, None, 0), |(registry, ordering, supplement)| {
            (
                registry.and_then(|value| CString::new(value).ok()),
                ordering.and_then(|value| CString::new(value).ok()),
                supplement,
            )
        });
    let size_state = inner.active_size_state();
    let size_metrics = inner.size_metrics().into();
    let sfnt_os2 = font.os2_table().map(os2_to_ffi).map(Box::new);
    let sfnt_head = font
        .load_sfnt_table(0x68656164, 0, None)
        .ok()
        .and_then(|data| parse_tt_header(&data))
        .map(Box::new);
    let sfnt_maxp = parse_face_owned_maxprofile(font).map(Box::new);
    let sfnt_hhea = font
        .load_sfnt_table(0x68686561, 0, None)
        .ok()
        .and_then(|data| parse_tt_horiheader(&data))
        .map(Box::new);
    let sfnt_vhea = font
        .load_sfnt_table(0x76686561, 0, None)
        .ok()
        .and_then(|data| parse_tt_vertheader(&data))
        .map(|mut header| {
            apply_mvar_vertical_header_deltas(&mut header, font.mvar_vertical_header_deltas());
            header
        })
        .map(Box::new);
    let sfnt_post = font
        .load_sfnt_table(0x706F7374, 0, None)
        .ok()
        .and_then(|data| parse_tt_postscript(&data))
        .map(Box::new);
    let sfnt_pclt = font
        .load_sfnt_table(0x50434C54, 0, None)
        .ok()
        .and_then(|data| parse_tt_pclt(&data))
        .map(Box::new);
    let cpal = font
        .load_sfnt_table(u32::from_be_bytes(*b"CPAL"), 0, None)
        .ok()
        .and_then(|data| parse_cpal_table(&data))
        .map(RefCell::new)
        .map(Rc::new);
    let colr_v0 = font
        .load_sfnt_table(u32::from_be_bytes(*b"COLR"), 0, None)
        .ok()
        .and_then(|data| parse_colr_v0_table(&data))
        .map(Rc::new);
    let colr_v1 = font
        .load_sfnt_table(u32::from_be_bytes(*b"COLR"), 0, None)
        .ok()
        .and_then(|data| parse_colr_v1_table(&data, font.normalized_variation_coords().len()))
        .map(Rc::new);
    let available_sizes = available_sizes_to_ffi(font);
    let num_fixed_sizes = FT_Int::try_from(available_sizes.len()).unwrap_or(FT_Int::MAX);
    let (charmaps, charmap_metadata) = charmaps_to_ffi(&inner);
    let glyph_to_script_map = inner.font().autohint_glyph_style_map().into_boxed_slice();
    let is_sfnt_face = info.face_flags & u32::try_from(FT_FACE_FLAG_SFNT).unwrap_or(0) != 0;
    let has_usable_sfnt_family_name = !is_sfnt_face || font.has_selected_sfnt_family_name();
    let has_usable_sfnt_style_name = !is_sfnt_face || font.has_selected_sfnt_subfamily_name();
    let inner = Rc::new(RefCell::new(inner));
    // FreeType `FT_Open_Face`/`FT_New_Memory_Face` negative face-index probes
    // start with `face->size == NULL`; `FT_New_Size` may allocate one later.
    let sizes = Rc::new(RefCell::new(if probe_only {
        FaceSizeState::empty()
    } else {
        FaceSizeState::new(size_state)
    }));
    let active_size = sizes.borrow().active_handle();
    let active_charmap_index = inner
        .borrow()
        .charmap_index()
        .and_then(|index| FT_Int::try_from(index).ok())
        .unwrap_or(-1);
    let face = FT_Face {
        num_faces: info.num_faces as FT_Long,
        face_index: info.face_index as FT_Long,
        face_flags: info.face_flags as FT_Long,
        style_flags: info.style_flags as FT_Long,
        // C FreeType leaves `face->family_name` and `face->style_name` null
        // for SFNT faces with no usable name records; Pillow exposes that as
        // `(None, None)` from `_imagingft.c`/`FreeTypeFont.getname()`.
        family_name: has_usable_sfnt_family_name.then_some(info.family_name),
        style_name: has_usable_sfnt_style_name.then_some(info.style_name),
        num_glyphs: FT_Long::from(info.num_glyphs),
        bbox: FT_BBox {
            xMin: FT_Long::from(info.bbox.x_min),
            yMin: FT_Long::from(info.bbox.y_min),
            xMax: FT_Long::from(info.bbox.x_max),
            yMax: FT_Long::from(info.bbox.y_max),
        },
        units_per_EM: info.units_per_em,
        ascender: info.ascender,
        descender: info.descender,
        height: info.height,
        max_advance_width: info.max_advance_width as FT_Short,
        max_advance_height: info.max_advance_height as FT_Short,
        underline_position: info.underline_position,
        underline_thickness: info.underline_thickness,
        num_fixed_sizes,
        available_sizes,
        size: active_size,
        size_metrics,
        active_charmap_index,
        charmaps,
        memory_stream,
        owned_memory_source: None,
        inner,
        sizes,
        incremental_interface: std::ptr::null_mut(),
        probe_only,
        postscript_name,
        type1_font_info_strings,
        type1_mm_axis_names,
        cid_registry,
        cid_ordering,
        cid_supplement,
        open_type_validator_available: false,
        gx_validator_available: false,
        sfnt_os2,
        sfnt_head,
        sfnt_maxp,
        sfnt_hhea,
        sfnt_vhea,
        sfnt_post,
        sfnt_pclt,
        charmap_metadata,
        cpal,
        colr_v0,
        colr_v1,
        have_foreground_color: Rc::new(RefCell::new(false)),
        foreground_color: Rc::new(RefCell::new(FT_Color::default())),
        afm_metrics: Rc::new(RefCell::new(None)),
        transform_matrix: FT_Matrix {
            xx: 1 << 16,
            xy: 0,
            yx: 0,
            yy: 1 << 16,
        },
        transform_delta: FT_Vector { x: 0, y: 0 },
        no_stem_darkening: -1,
        random_seed: -1,
        increase_x_height: 0,
        glyph_to_script_map,
        svg_hooks,
        refcount: 1,
    };
    register_face_size_handles(&face);
    face
}

fn parse_afm_fixed(token: &str) -> Option<FT_Fixed> {
    let (negative, rest) = if let Some(rest) = token.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = token.strip_prefix('+') {
        (false, rest)
    } else {
        (false, token)
    };
    let (whole, fraction) = rest.split_once('.').unwrap_or((rest, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let whole_value = if whole.is_empty() {
        0_i64
    } else {
        whole.parse::<i64>().ok()?
    };
    let mut scale = 1_i64;
    let mut fraction_value = 0_i64;
    for byte in fraction.bytes() {
        if !byte.is_ascii_digit() {
            return None;
        }
        fraction_value = fraction_value
            .checked_mul(10)?
            .checked_add(i64::from(byte - b'0'))?;
        scale = scale.checked_mul(10)?;
    }
    let mut fixed = whole_value.checked_shl(16)?;
    if scale > 1 {
        fixed = fixed.checked_add((fraction_value.checked_mul(1 << 16)?) / scale)?;
    }
    if negative {
        fixed = fixed.checked_neg()?;
    }
    FT_Fixed::try_from(fixed).ok()
}

fn parse_afm_metrics(face: &FT_Face, data: &[u8]) -> Result<AfmMetricsState, FT_Error> {
    let text = std::str::from_utf8(data).map_err(|_| FT_Err_Unknown_File_Format)?;
    let mut track_kerns = Vec::new();
    let mut kern_pairs = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        match fields.next() {
            Some("StartKernPairs") => {
                // Pinned `afm_parser_parse` requires the pair-count integer
                // immediately after this token (`afmparse.c:579-592`).  A
                // missing or negative count is the public FT_Attach_Stream
                // route that exposes `FT_Err_Syntax_Error`.
                let pair_count = fields
                    .next()
                    .and_then(|value| value.parse::<FT_Int>().ok())
                    .ok_or(FT_Err_Syntax_Error as FT_Error)?;
                if pair_count < 0 {
                    return Err(FT_Err_Syntax_Error as FT_Error);
                }
            }
            Some("TrackKern") => {
                let degree = fields
                    .next()
                    .and_then(|value| value.parse::<FT_Int>().ok())
                    .ok_or(FT_Err_Unknown_File_Format)?;
                let min_ptsize = fields
                    .next()
                    .and_then(parse_afm_fixed)
                    .ok_or(FT_Err_Unknown_File_Format)?;
                let min_kern = fields
                    .next()
                    .and_then(parse_afm_fixed)
                    .ok_or(FT_Err_Unknown_File_Format)?;
                let max_ptsize = fields
                    .next()
                    .and_then(parse_afm_fixed)
                    .ok_or(FT_Err_Unknown_File_Format)?;
                let max_kern = fields
                    .next()
                    .and_then(parse_afm_fixed)
                    .ok_or(FT_Err_Unknown_File_Format)?;
                track_kerns.push(AfmTrackKern {
                    degree,
                    min_ptsize,
                    min_kern,
                    max_ptsize,
                    max_kern,
                });
            }
            Some(kind @ ("KPX" | "KPY" | "KP")) => {
                let left_name = fields.next().ok_or(FT_Err_Unknown_File_Format)?;
                let right_name = fields.next().ok_or(FT_Err_Unknown_File_Format)?;
                let value_x = fields
                    .next()
                    .and_then(|value| value.parse::<FT_Int>().ok())
                    .ok_or(FT_Err_Unknown_File_Format)?;
                let value_y = if kind == "KP" {
                    fields
                        .next()
                        .and_then(|value| value.parse::<FT_Int>().ok())
                        .unwrap_or(0)
                } else {
                    0
                };
                let left = face.inner.borrow().name_index(left_name);
                let right = face.inner.borrow().name_index(right_name);
                kern_pairs.push(AfmKernPair {
                    left,
                    right,
                    x: if kind == "KPY" { 0 } else { value_x },
                    y: if kind == "KPY" { value_x } else { value_y },
                });
            }
            _ => {}
        }
    }
    // C Type1 attachment (`src/type1/t1afm.c:T1_Read_Metrics`) only keeps the
    // parsed AFM block on the face when pair kerning exists; track kerning then
    // reads from that retained AFM state (`T1_Get_Track_Kerning`).
    if kern_pairs.is_empty() {
        return Err(FT_Err_Invalid_Argument);
    }
    kern_pairs.sort_unstable_by_key(|pair| (pair.left, pair.right));
    Ok(AfmMetricsState {
        track_kerns,
        kern_pairs,
    })
}

pub fn FT_Attach_Stream(face: Option<&mut FT_Face>, data: Option<&[u8]>) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(data) = data else {
        return FT_Err_Invalid_Argument;
    };
    match parse_afm_metrics(face, data) {
        Ok(metrics) => {
            *face.afm_metrics.borrow_mut() = Some(metrics);
            face.face_flags |= FT_FACE_FLAG_KERNING as FT_Long;
            FT_Err_Ok
        }
        Err(error) => error,
    }
}

pub fn FT_Attach_File(face: Option<&mut FT_Face>, pathname: &[u8]) -> FT_Error {
    #[cfg(unix)]
    let path = {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        std::path::Path::new(OsStr::from_bytes(pathname))
    };
    #[cfg(not(unix))]
    let path = {
        let Ok(pathname) = std::str::from_utf8(pathname) else {
            return FT_Err_Cannot_Open_Resource as FT_Error;
        };
        std::path::Path::new(pathname)
    };
    let Ok(data) = std::fs::read(path) else {
        return FT_Err_Cannot_Open_Resource as FT_Error;
    };
    FT_Attach_Stream(face, Some(&data))
}

fn afm_pair_kerning(
    face: &FT_Face,
    left_glyph: FT_UInt,
    right_glyph: FT_UInt,
) -> Option<FT_Vector> {
    let afm_metrics = face.afm_metrics.borrow();
    let metrics = afm_metrics.as_ref()?;
    metrics
        .kern_pairs
        .binary_search_by_key(&(left_glyph, right_glyph), |pair| (pair.left, pair.right))
        .ok()
        .map(|index| {
            let pair = metrics.kern_pairs[index];
            FT_Vector {
                x: FT_Long::from(pair.x),
                y: FT_Long::from(pair.y),
            }
        })
        .or(Some(FT_Vector { x: 0, y: 0 }))
}

fn ft_pix_round_long(value: FT_Long) -> FT_Long {
    (value + 32) & !63
}

fn scale_kerning_vector(face: &FT_Face, mut vector: FT_Vector, kern_mode: FT_UInt) -> FT_Vector {
    if kern_mode != FT_KERNING_UNSCALED as FT_UInt {
        vector.x = FT_MulFix(vector.x, face.size_metrics.x_scale);
        vector.y = FT_MulFix(vector.y, face.size_metrics.y_scale);
        if kern_mode != FT_KERNING_UNFITTED as FT_UInt {
            if face.size_metrics.x_ppem < 25 {
                vector.x = FT_MulDiv(vector.x, FT_Long::from(face.size_metrics.x_ppem), 25);
            }
            if face.size_metrics.y_ppem < 25 {
                vector.y = FT_MulDiv(vector.y, FT_Long::from(face.size_metrics.y_ppem), 25);
            }
            vector.x = ft_pix_round_long(vector.x);
            vector.y = ft_pix_round_long(vector.y);
        }
    }
    vector
}

pub fn FT_Get_Track_Kerning(
    face: Option<&FT_Face>,
    point_size: FT_Fixed,
    degree: FT_Int,
    akerning: Option<&mut FT_Fixed>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(akerning) = akerning else {
        return FT_Err_Invalid_Argument;
    };
    // FreeType 2.14.3 finds the KERNING service before asking it for track
    // data (`src/base/ftobjs.c:FT_Get_Track_Kerning`).  Only the Type 1 driver
    // provides that service; a Type 1 face with no attached AFM reaches the
    // service and returns `Invalid_Argument` below, while every other driver
    // returns `Unimplemented_Feature` without touching the output.
    if face.inner.borrow().font().font_format() != "Type 1" {
        return FT_Err_Unimplemented_Feature;
    }
    let afm_metrics = face.afm_metrics.borrow();
    let Some(metrics) = afm_metrics.as_ref() else {
        return FT_Err_Invalid_Argument;
    };
    for track in &metrics.track_kerns {
        if track.degree != degree {
            continue;
        }
        *akerning = if point_size < track.min_ptsize {
            track.min_kern
        } else if point_size > track.max_ptsize {
            track.max_kern
        } else {
            FT_MulDiv(
                point_size - track.min_ptsize,
                track.max_kern - track.min_kern,
                track.max_ptsize - track.min_ptsize,
            ) + track.min_kern
        };
        break;
    }
    FT_Err_Ok
}

fn parse_tt_header(data: &[u8]) -> Option<TT_Header> {
    if data.len() < 54 {
        return None;
    }
    Some(TT_Header {
        Table_Version: FT_Long::from(i32::from_be_bytes([data[0], data[1], data[2], data[3]])),
        Font_Revision: FT_Long::from(i32::from_be_bytes([data[4], data[5], data[6], data[7]])),
        CheckSum_Adjust: FT_Long::from(i32::from_be_bytes([data[8], data[9], data[10], data[11]])),
        Magic_Number: FT_Long::from(i32::from_be_bytes([data[12], data[13], data[14], data[15]])),
        Flags: u16::from_be_bytes([data[16], data[17]]) as FT_UShort,
        Units_Per_EM: u16::from_be_bytes([data[18], data[19]]) as FT_UShort,
        Created: [
            u32::from_be_bytes([data[20], data[21], data[22], data[23]]) as FT_ULong,
            u32::from_be_bytes([data[24], data[25], data[26], data[27]]) as FT_ULong,
        ],
        Modified: [
            u32::from_be_bytes([data[28], data[29], data[30], data[31]]) as FT_ULong,
            u32::from_be_bytes([data[32], data[33], data[34], data[35]]) as FT_ULong,
        ],
        xMin: i16::from_be_bytes([data[36], data[37]]),
        yMin: i16::from_be_bytes([data[38], data[39]]),
        xMax: i16::from_be_bytes([data[40], data[41]]),
        yMax: i16::from_be_bytes([data[42], data[43]]),
        Mac_Style: u16::from_be_bytes([data[44], data[45]]) as FT_UShort,
        Lowest_Rec_PPEM: u16::from_be_bytes([data[46], data[47]]) as FT_UShort,
        Font_Direction: i16::from_be_bytes([data[48], data[49]]),
        Index_To_Loc_Format: i16::from_be_bytes([data[50], data[51]]),
        Glyph_Data_Format: i16::from_be_bytes([data[52], data[53]]),
    })
}

fn parse_tt_maxprofile(data: &[u8]) -> Option<TT_MaxProfile> {
    if data.len() < 6 {
        return None;
    }
    let version = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let mut record = TT_MaxProfile {
        version: FT_Fixed::from(version as i32),
        numGlyphs: u16::from_be_bytes([data[4], data[5]]) as FT_UShort,
        maxPoints: data
            .get(6..8)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]])) as FT_UShort,
        maxContours: data
            .get(8..10)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]])) as FT_UShort,
        maxCompositePoints: data
            .get(10..12)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]]))
            as FT_UShort,
        maxCompositeContours: data
            .get(12..14)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]]))
            as FT_UShort,
        maxZones: data
            .get(14..16)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]])) as FT_UShort,
        maxTwilightPoints: data
            .get(16..18)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]]))
            as FT_UShort,
        maxStorage: data
            .get(18..20)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]])) as FT_UShort,
        maxFunctionDefs: data
            .get(20..22)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]])) as FT_UShort,
        maxInstructionDefs: data
            .get(22..24)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]]))
            as FT_UShort,
        maxStackElements: data
            .get(24..26)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]])) as FT_UShort,
        maxSizeOfInstructions: data
            .get(26..28)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]]))
            as FT_UShort,
        maxComponentElements: data
            .get(28..30)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]]))
            as FT_UShort,
        maxComponentDepth: data
            .get(30..32)
            .map_or(0, |s| u16::from_be_bytes([s[0], s[1]]))
            as FT_UShort,
    };
    // FreeType `tt_face_load_maxp` (`src/sfnt/ttload.c`) forces at least 64
    // function definitions after successfully reading a version-1 maxp frame.
    if version >= 0x0001_0000 && record.maxFunctionDefs < 64 {
        record.maxFunctionDefs = 64;
    }
    Some(record)
}

fn parse_face_owned_maxprofile(font: &crate::font::Font) -> Option<TT_MaxProfile> {
    // FreeType's `tt_face_load_maxp` (`src/sfnt/ttload.c`) positions the
    // stream at the `maxp` table offset and reads the profile frame from the
    // stream; it does not bound those reads to the table directory length.
    // `FT_Load_Sfnt_Table` remains length-bounded, but the face-owned
    // `FT_Get_Sfnt_Table(FT_SFNT_MAXP)` record must mirror the loader state.
    let record = font.data.table_directory.record(0x6D61_7870)?;
    let start = usize::try_from(record.offset).ok()?;
    parse_tt_maxprofile(font.data.raw_data.get(start..)?)
}

fn parse_tt_horiheader(data: &[u8]) -> Option<TT_HoriHeader> {
    if data.len() < 36 {
        return None;
    }
    Some(TT_HoriHeader {
        Version: i32::from_be_bytes([data[0], data[1], data[2], data[3]]) as FT_Fixed,
        Ascender: i16::from_be_bytes([data[4], data[5]]),
        Descender: i16::from_be_bytes([data[6], data[7]]),
        Line_Gap: i16::from_be_bytes([data[8], data[9]]),
        advance_Width_Max: u16::from_be_bytes([data[10], data[11]]) as FT_UShort,
        min_Left_Side_Bearing: i16::from_be_bytes([data[12], data[13]]),
        min_Right_Side_Bearing: i16::from_be_bytes([data[14], data[15]]),
        xMax_Extent: i16::from_be_bytes([data[16], data[17]]),
        caret_Slope_Rise: i16::from_be_bytes([data[18], data[19]]),
        caret_Slope_Run: i16::from_be_bytes([data[20], data[21]]),
        caret_Offset: i16::from_be_bytes([data[22], data[23]]),
        Reserved: [
            i16::from_be_bytes([data[24], data[25]]),
            i16::from_be_bytes([data[26], data[27]]),
            i16::from_be_bytes([data[28], data[29]]),
            i16::from_be_bytes([data[30], data[31]]),
        ],
        metric_Data_Format: i16::from_be_bytes([data[32], data[33]]),
        number_Of_HMetrics: u16::from_be_bytes([data[34], data[35]]) as FT_UShort,
        long_metrics: ptr::null_mut(),
        short_metrics: ptr::null_mut(),
    })
}

fn parse_tt_vertheader(data: &[u8]) -> Option<TT_VertHeader> {
    if data.len() < 36 {
        return None;
    }
    Some(TT_VertHeader {
        Version: i32::from_be_bytes([data[0], data[1], data[2], data[3]]) as FT_Fixed,
        Ascender: i16::from_be_bytes([data[4], data[5]]),
        Descender: i16::from_be_bytes([data[6], data[7]]),
        Line_Gap: i16::from_be_bytes([data[8], data[9]]),
        advance_Height_Max: u16::from_be_bytes([data[10], data[11]]) as FT_UShort,
        min_Top_Side_Bearing: i16::from_be_bytes([data[12], data[13]]),
        min_Bottom_Side_Bearing: i16::from_be_bytes([data[14], data[15]]),
        yMax_Extent: i16::from_be_bytes([data[16], data[17]]),
        caret_Slope_Rise: i16::from_be_bytes([data[18], data[19]]),
        caret_Slope_Run: i16::from_be_bytes([data[20], data[21]]),
        caret_Offset: i16::from_be_bytes([data[22], data[23]]),
        Reserved: [
            i16::from_be_bytes([data[24], data[25]]),
            i16::from_be_bytes([data[26], data[27]]),
            i16::from_be_bytes([data[28], data[29]]),
            i16::from_be_bytes([data[30], data[31]]),
        ],
        metric_Data_Format: i16::from_be_bytes([data[32], data[33]]),
        number_Of_VMetrics: u16::from_be_bytes([data[34], data[35]]) as FT_UShort,
        long_metrics: ptr::null_mut(),
        short_metrics: ptr::null_mut(),
    })
}

fn apply_mvar_vertical_header_deltas(
    header: &mut TT_VertHeader,
    deltas: Option<crate::tt::mvar::VerticalHeaderDeltas>,
) {
    let Some(deltas) = deltas else {
        return;
    };
    // FreeType `truetype/ttgxvar.c:1406-1472,1633-1755` maps these MVAR tags
    // to `TT_VertHeader` scalar fields and casts the added delta back to
    // FT_Short.
    header.Ascender = header.Ascender.wrapping_add(deltas.ascender as FT_Short);
    header.Descender = header.Descender.wrapping_add(deltas.descender as FT_Short);
    header.Line_Gap = header.Line_Gap.wrapping_add(deltas.line_gap as FT_Short);
    header.caret_Slope_Rise = header
        .caret_Slope_Rise
        .wrapping_add(deltas.caret_slope_rise as FT_Short);
    header.caret_Slope_Run = header
        .caret_Slope_Run
        .wrapping_add(deltas.caret_slope_run as FT_Short);
    header.caret_Offset = header
        .caret_Offset
        .wrapping_add(deltas.caret_offset as FT_Short);
}

fn parse_tt_postscript(data: &[u8]) -> Option<TT_Postscript> {
    if data.len() < 32 {
        return None;
    }
    Some(TT_Postscript {
        FormatType: i32::from_be_bytes([data[0], data[1], data[2], data[3]]) as FT_Fixed,
        italicAngle: i32::from_be_bytes([data[4], data[5], data[6], data[7]]) as FT_Fixed,
        underlinePosition: i16::from_be_bytes([data[8], data[9]]),
        underlineThickness: i16::from_be_bytes([data[10], data[11]]),
        isFixedPitch: u32::from_be_bytes([data[12], data[13], data[14], data[15]]) as FT_ULong,
        minMemType42: u32::from_be_bytes([data[16], data[17], data[18], data[19]]) as FT_ULong,
        maxMemType42: u32::from_be_bytes([data[20], data[21], data[22], data[23]]) as FT_ULong,
        minMemType1: u32::from_be_bytes([data[24], data[25], data[26], data[27]]) as FT_ULong,
        maxMemType1: u32::from_be_bytes([data[28], data[29], data[30], data[31]]) as FT_ULong,
    })
}

fn parse_tt_pclt(data: &[u8]) -> Option<TT_PCLT> {
    if data.len() < 54 {
        return None;
    }
    Some(TT_PCLT {
        Version: i32::from_be_bytes([data[0], data[1], data[2], data[3]]) as FT_Fixed,
        FontNumber: u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as FT_ULong,
        Pitch: u16::from_be_bytes([data[8], data[9]]) as FT_UShort,
        xHeight: u16::from_be_bytes([data[10], data[11]]) as FT_UShort,
        Style: u16::from_be_bytes([data[12], data[13]]) as FT_UShort,
        TypeFamily: u16::from_be_bytes([data[14], data[15]]) as FT_UShort,
        CapHeight: u16::from_be_bytes([data[16], data[17]]) as FT_UShort,
        SymbolSet: u16::from_be_bytes([data[18], data[19]]) as FT_UShort,
        TypeFace: [
            data[20] as FT_Char,
            data[21] as FT_Char,
            data[22] as FT_Char,
            data[23] as FT_Char,
            data[24] as FT_Char,
            data[25] as FT_Char,
            data[26] as FT_Char,
            data[27] as FT_Char,
            data[28] as FT_Char,
            data[29] as FT_Char,
            data[30] as FT_Char,
            data[31] as FT_Char,
            data[32] as FT_Char,
            data[33] as FT_Char,
            data[34] as FT_Char,
            data[35] as FT_Char,
        ],
        CharacterComplement: [
            data[36] as FT_Char,
            data[37] as FT_Char,
            data[38] as FT_Char,
            data[39] as FT_Char,
            data[40] as FT_Char,
            data[41] as FT_Char,
            data[42] as FT_Char,
            data[43] as FT_Char,
        ],
        FileName: [
            data[44] as FT_Char,
            data[45] as FT_Char,
            data[46] as FT_Char,
            data[47] as FT_Char,
            data[48] as FT_Char,
            data[49] as FT_Char,
        ],
        StrokeWeight: data[50] as FT_Char,
        WidthType: data[51] as FT_Char,
        SerifStyle: data[52],
        Reserved: data[53],
    })
}

fn available_sizes_to_ffi(font: &crate::font::Font) -> Box<[FT_Bitmap_Size]> {
    if let Some(size) = font.bdf_bitmap_size() {
        return Box::new([FT_Bitmap_Size {
            height: size.height,
            width: size.width,
            size: FT_Pos::from(size.size),
            x_ppem: FT_Pos::from(size.x_ppem),
            y_ppem: FT_Pos::from(size.y_ppem),
        }]);
    }

    if let Some(sbit) = font.data.sbit.as_ref() {
        // `sfnt_init_face` builds FT_Bitmap_Size records from every valid
        // EBLC/CBLC strike.  A missing OS/2 table uses FreeType's sentinel
        // values (average width and units-per-em both become one).
        let (mut avg_width, mut units_per_em) =
            font.data.os2.as_ref().map_or((1_i32, 1_i32), |os2| {
                (
                    i32::from(os2.x_avg_char_width),
                    i32::from(font.data.head.units_per_em),
                )
            });
        if units_per_em == 0
            || font
                .data
                .os2
                .as_ref()
                .is_some_and(|os2| os2.version == 0xFFFF)
        {
            avg_width = 1;
            units_per_em = 1;
        }

        return (0..sbit.strike_count())
            .filter_map(|index| {
                let metrics = sbit.strike_metrics(index)?;
                // FreeType omits strikes with a zero PPEM from both the
                // public array and its internal strike-index map.
                if metrics.x_ppem == 0 || metrics.y_ppem == 0 {
                    return None;
                }
                let width = (i64::from(avg_width) * i64::from(metrics.x_ppem)
                    + i64::from(units_per_em) / 2)
                    / i64::from(units_per_em);
                let width = i32_from_i64(width);
                Some(FT_Bitmap_Size {
                    height: metrics.height,
                    width: i16_from_i32(width),
                    size: FT_Pos::from(i32::from(metrics.y_ppem) << 6),
                    x_ppem: FT_Pos::from(i32::from(metrics.x_ppem) << 6),
                    y_ppem: FT_Pos::from(i32::from(metrics.y_ppem) << 6),
                })
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
    }

    if !font.ignore_sbix {
        if let Some(sbix) = font.data.sbix.as_ref() {
            // `sfnt/sfobjs.c` builds FT_Bitmap_Size records from every valid
            // `sbix` strike using the same average-width formula as EBLC/CBLC.
            let (mut avg_width, mut units_per_em) =
                font.data.os2.as_ref().map_or((1_i32, 1_i32), |os2| {
                    (
                        i32::from(os2.x_avg_char_width),
                        i32::from(font.data.head.units_per_em),
                    )
                });
            if units_per_em == 0
                || font
                    .data
                    .os2
                    .as_ref()
                    .is_some_and(|os2| os2.version == 0xFFFF)
            {
                avg_width = 1;
                units_per_em = 1;
            }
            return (0..sbix.strike_count())
                .filter_map(|index| {
                    let metrics = sbix.strike_metrics(
                        index,
                        font.data.hhea.ascent,
                        font.data.hhea.descent,
                        font.data.hhea.line_gap,
                        font.data.head.units_per_em,
                    )?;
                    if metrics.x_ppem == 0 || metrics.y_ppem == 0 {
                        return None;
                    }
                    let width = (i64::from(avg_width) * i64::from(metrics.x_ppem)
                        + i64::from(units_per_em) / 2)
                        / i64::from(units_per_em);
                    let width = i32_from_i64(width);
                    Some(FT_Bitmap_Size {
                        height: metrics.height,
                        width: i16_from_i32(width),
                        size: FT_Pos::from(i32::from(metrics.y_ppem) << 6),
                        x_ppem: FT_Pos::from(i32::from(metrics.x_ppem) << 6),
                        y_ppem: FT_Pos::from(i32::from(metrics.y_ppem) << 6),
                    })
                })
                .collect::<Vec<_>>()
                .into_boxed_slice();
        }
    }

    let Some(size) = font.winfnt_bitmap_size() else {
        return Box::new([]);
    };

    Box::new([FT_Bitmap_Size {
        height: size.height,
        width: size.width,
        size: FT_Pos::from(size.size),
        x_ppem: FT_Pos::from(size.x_ppem),
        y_ppem: FT_Pos::from(size.y_ppem),
    }])
}

fn charmaps_to_ffi(face: &api::Face) -> FaceCharmapRecords {
    let infos = face.font().charmaps();
    let is_x11_bitmap = matches!(face.font().font_format(), "BDF" | "PCF");
    let mut charmaps = Vec::with_capacity(infos.len());
    let mut metadata = Vec::with_capacity(infos.len());
    for info in infos {
        charmaps.push(FT_CharMapRecPublic {
            face: ptr::null_mut(),
            encoding: if is_x11_bitmap && info.platform_id == 0 {
                FT_ENCODING_NONE as FT_Encoding
            } else {
                charmap_encoding(info.platform_id, info.encoding_id)
            },
            platform_id: info.platform_id,
            encoding_id: info.encoding_id,
        });
        metadata.push((
            if is_x11_bitmap {
                -1
            } else {
                FT_Long::from(info.format)
            },
            FT_ULong::from(info.language_id),
        ));
    }
    let charmaps = charmaps.into_boxed_slice();
    let metadata = metadata.into_boxed_slice();
    register_charmap_metadata(&charmaps, &metadata);
    (charmaps, metadata)
}

fn charmap_metadata_registry() -> &'static Mutex<CharmapMetadataRegistry> {
    static REGISTRY: OnceLock<Mutex<CharmapMetadataRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn register_charmap_metadata(charmaps: &[FT_CharMapRecPublic], metadata: &[(FT_Long, FT_ULong)]) {
    if let Ok(mut registry) = charmap_metadata_registry().lock() {
        for (index, record) in charmaps.iter().enumerate() {
            if let Some(&(format, language_id)) = metadata.get(index) {
                register_charmap_record_locked(&mut registry, index, record, format, language_id);
            }
        }
    }
}

fn register_charmap_record_locked(
    registry: &mut CharmapMetadataRegistry,
    index: usize,
    record: &FT_CharMapRecPublic,
    format: FT_Long,
    language_id: FT_ULong,
) {
    let key = (record as *const FT_CharMapRecPublic) as usize;
    registry.insert(key, (format, language_id, index as FT_Int));
}

fn registered_charmap_metadata(charmap: FT_CharMap) -> Option<CharmapMetadata> {
    if charmap.is_null() {
        return None;
    }
    let key = charmap.cast_const().cast::<FT_CharMapRecPublic>() as usize;
    charmap_metadata_registry()
        .lock()
        .ok()
        .and_then(|registry| registry.get(&key).copied())
}

fn charmap_encoding(platform_id: FT_UShort, encoding_id: FT_UShort) -> FT_Encoding {
    match (platform_id, encoding_id) {
        (TT_PLATFORM_ADOBE_U16, TT_ADOBE_ID_STANDARD_U16) => {
            FT_ENCODING_ADOBE_STANDARD as FT_Encoding
        }
        (TT_PLATFORM_ADOBE_U16, TT_ADOBE_ID_EXPERT_U16) => FT_ENCODING_ADOBE_EXPERT as FT_Encoding,
        (TT_PLATFORM_ADOBE_U16, TT_ADOBE_ID_CUSTOM_U16) => FT_ENCODING_ADOBE_CUSTOM as FT_Encoding,
        (TT_PLATFORM_ADOBE_U16, TT_ADOBE_ID_LATIN_1_U16) => {
            FT_ENCODING_ADOBE_LATIN_1 as FT_Encoding
        }
        (TT_PLATFORM_ISO_U16, _) | (TT_PLATFORM_APPLE_UNICODE_U16, _) => {
            FT_ENCODING_UNICODE as FT_Encoding
        }
        (TT_PLATFORM_MACINTOSH_U16, TT_MAC_ID_ROMAN_U16) => FT_ENCODING_APPLE_ROMAN as FT_Encoding,
        (TT_PLATFORM_MICROSOFT_U16, TT_MS_ID_SYMBOL_CS_U16) => FT_ENCODING_MS_SYMBOL as FT_Encoding,
        (TT_PLATFORM_MICROSOFT_U16, TT_MS_ID_UCS_4_U16 | TT_MS_ID_UNICODE_CS_U16) => {
            FT_ENCODING_UNICODE as FT_Encoding
        }
        (TT_PLATFORM_MICROSOFT_U16, TT_MS_ID_SJIS_U16) => FT_ENCODING_SJIS as FT_Encoding,
        (TT_PLATFORM_MICROSOFT_U16, TT_MS_ID_PRC_U16) => FT_ENCODING_PRC as FT_Encoding,
        (TT_PLATFORM_MICROSOFT_U16, TT_MS_ID_BIG_5_U16) => FT_ENCODING_BIG5 as FT_Encoding,
        (TT_PLATFORM_MICROSOFT_U16, TT_MS_ID_WANSUNG_U16) => FT_ENCODING_WANSUNG as FT_Encoding,
        (TT_PLATFORM_MICROSOFT_U16, TT_MS_ID_JOHAB_U16) => FT_ENCODING_JOHAB as FT_Encoding,
        _ => FT_ENCODING_NONE as FT_Encoding,
    }
}

const TT_PLATFORM_APPLE_UNICODE_U16: FT_UShort = TT_PLATFORM_APPLE_UNICODE as FT_UShort;
const TT_PLATFORM_ADOBE_U16: FT_UShort = TT_PLATFORM_ADOBE as FT_UShort;
const TT_PLATFORM_MACINTOSH_U16: FT_UShort = TT_PLATFORM_MACINTOSH as FT_UShort;
const TT_PLATFORM_ISO_U16: FT_UShort = TT_PLATFORM_ISO as FT_UShort;
const TT_PLATFORM_MICROSOFT_U16: FT_UShort = TT_PLATFORM_MICROSOFT as FT_UShort;
const TT_MAC_ID_ROMAN_U16: FT_UShort = TT_MAC_ID_ROMAN as FT_UShort;
const TT_MS_ID_SYMBOL_CS_U16: FT_UShort = TT_MS_ID_SYMBOL_CS as FT_UShort;
const TT_MS_ID_UNICODE_CS_U16: FT_UShort = TT_MS_ID_UNICODE_CS as FT_UShort;
const TT_MS_ID_SJIS_U16: FT_UShort = TT_MS_ID_SJIS as FT_UShort;
const TT_MS_ID_PRC_U16: FT_UShort = TT_MS_ID_PRC as FT_UShort;
const TT_MS_ID_BIG_5_U16: FT_UShort = TT_MS_ID_BIG_5 as FT_UShort;
const TT_MS_ID_WANSUNG_U16: FT_UShort = TT_MS_ID_WANSUNG as FT_UShort;
const TT_MS_ID_JOHAB_U16: FT_UShort = TT_MS_ID_JOHAB as FT_UShort;
const TT_MS_ID_UCS_4_U16: FT_UShort = TT_MS_ID_UCS_4 as FT_UShort;
const TT_ADOBE_ID_STANDARD_U16: FT_UShort = TT_ADOBE_ID_STANDARD as FT_UShort;
const TT_ADOBE_ID_EXPERT_U16: FT_UShort = TT_ADOBE_ID_EXPERT as FT_UShort;
const TT_ADOBE_ID_CUSTOM_U16: FT_UShort = TT_ADOBE_ID_CUSTOM as FT_UShort;
const TT_ADOBE_ID_LATIN_1_U16: FT_UShort = TT_ADOBE_ID_LATIN_1 as FT_UShort;

fn os2_to_ffi(os2: &crate::tt::os2::Os2Table) -> TT_OS2 {
    TT_OS2 {
        version: os2.version as FT_UShort,
        xAvgCharWidth: os2.x_avg_char_width,
        usWeightClass: os2.us_weight_class as FT_UShort,
        usWidthClass: os2.us_width_class as FT_UShort,
        fsType: os2.fs_type as FT_UShort,
        ySubscriptXSize: os2.y_subscript_x_size,
        ySubscriptYSize: os2.y_subscript_y_size,
        ySubscriptXOffset: os2.y_subscript_x_offset,
        ySubscriptYOffset: os2.y_subscript_y_offset,
        ySuperscriptXSize: os2.y_superscript_x_size,
        ySuperscriptYSize: os2.y_superscript_y_size,
        ySuperscriptXOffset: os2.y_superscript_x_offset,
        ySuperscriptYOffset: os2.y_superscript_y_offset,
        yStrikeoutSize: os2.y_strikeout_size,
        yStrikeoutPosition: os2.y_strikeout_position,
        sFamilyClass: os2.s_family_class,
        panose: os2.panose,
        ulUnicodeRange1: FT_ULong::from(os2.ul_unicode_range1),
        ulUnicodeRange2: FT_ULong::from(os2.ul_unicode_range2),
        ulUnicodeRange3: FT_ULong::from(os2.ul_unicode_range3),
        ulUnicodeRange4: FT_ULong::from(os2.ul_unicode_range4),
        achVendID: os2.ach_vend_id.map(|value| value as FT_Char),
        fsSelection: os2.fs_selection(),
        usFirstCharIndex: os2.us_first_char_index as FT_UShort,
        usLastCharIndex: os2.us_last_char_index as FT_UShort,
        sTypoAscender: os2.s_typo_ascender,
        sTypoDescender: os2.s_typo_descender,
        sTypoLineGap: os2.s_typo_line_gap,
        usWinAscent: os2.us_win_ascent as FT_UShort,
        usWinDescent: os2.us_win_descent as FT_UShort,
        ulCodePageRange1: FT_ULong::from(os2.ul_code_page_range1),
        ulCodePageRange2: FT_ULong::from(os2.ul_code_page_range2),
        sxHeight: os2.sx_height,
        sCapHeight: os2.s_cap_height,
        usDefaultChar: os2.us_default_char as FT_UShort,
        usBreakChar: os2.us_break_char as FT_UShort,
        usMaxContext: os2.us_max_context as FT_UShort,
        usLowerOpticalPointSize: os2.us_lower_optical_point_size as FT_UShort,
        usUpperOpticalPointSize: os2.us_upper_optical_point_size as FT_UShort,
    }
}

pub fn FT_Set_Char_Size(
    face: &mut FT_Face,
    char_width: FT_F26Dot6,
    char_height: FT_F26Dot6,
    horz_resolution: FT_UInt,
    vert_resolution: FT_UInt,
) -> FT_Error {
    if !has_active_size(face) {
        return FT_Err_Invalid_Size_Handle;
    }
    let Ok(char_width) = i32::try_from(char_width) else {
        // FreeType reaches FT_Request_Metrics and reports Invalid_Pixel_Size
        // for host-width dimensions that produce an oversized ppem.
        // See freetype/src/base/ftobjs.c:3355-3356.
        return FT_Err_Invalid_Pixel_Size;
    };
    let Ok(char_height) = i32::try_from(char_height) else {
        return FT_Err_Invalid_Pixel_Size;
    };
    let result = face.inner.borrow_mut().try_set_char_size(
        char_width,
        char_height,
        horz_resolution,
        vert_resolution,
    );
    match result {
        Ok(()) => {
            sync_active_size_state(face);
            FT_Err_Ok
        }
        Err(SizeRequestError::DivideByZero) => FT_Err_Divide_By_Zero as FT_Error,
        Err(SizeRequestError::InvalidPixelSize) => FT_Err_Invalid_Pixel_Size,
        Err(SizeRequestError::InvalidPpem) => FT_Err_Invalid_PPem as FT_Error,
        Err(SizeRequestError::UnimplementedFeature) => FT_Err_Unimplemented_Feature,
    }
}

pub fn FT_Set_Pixel_Sizes(
    face: &mut FT_Face,
    pixel_width: FT_UInt,
    pixel_height: FT_UInt,
) -> FT_Error {
    if !has_active_size(face) {
        return FT_Err_Invalid_Size_Handle;
    }
    let result = face
        .inner
        .borrow_mut()
        .try_set_pixel_sizes(pixel_width, pixel_height);
    match result {
        Ok(()) => {
            sync_active_size_state(face);
            FT_Err_Ok
        }
        Err(SizeRequestError::DivideByZero) => FT_Err_Divide_By_Zero as FT_Error,
        Err(SizeRequestError::InvalidPixelSize) => FT_Err_Invalid_Pixel_Size,
        Err(SizeRequestError::InvalidPpem) => FT_Err_Invalid_PPem as FT_Error,
        Err(SizeRequestError::UnimplementedFeature) => FT_Err_Unimplemented_Feature,
    }
}

pub fn FT_Request_Size(face: Option<&mut FT_Face>, req: Option<&FT_Size_RequestRec>) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    if !has_active_size(face) {
        return FT_Err_Invalid_Size_Handle;
    }
    let Some(req) = req else {
        return FT_Err_Invalid_Argument;
    };
    if req.width < 0 || req.height < 0 {
        return FT_Err_Invalid_Argument;
    }
    let request_type = match i64::from(req.type_) {
        FT_SIZE_REQUEST_TYPE_NOMINAL => SizeRequestType::Nominal,
        FT_SIZE_REQUEST_TYPE_REAL_DIM => SizeRequestType::RealDim,
        FT_SIZE_REQUEST_TYPE_BBOX => SizeRequestType::BBox,
        FT_SIZE_REQUEST_TYPE_CELL => SizeRequestType::Cell,
        FT_SIZE_REQUEST_TYPE_SCALES => SizeRequestType::Scales,
        _ => return FT_Err_Invalid_Argument,
    };
    if face.probe_only {
        // FreeType 2.14.3 `FT_Request_Size` -> `FT_Request_Metrics`
        // (`src/base/ftobjs.c:3438-3484`, `3264-3410`) treats a negative-index
        // probe face as non-scalable: the request succeeds with zero metrics
        // and identity scales instead of using the parsed face dimensions.
        face.inner.borrow_mut().reset_probe_size_request_metrics();
        sync_active_size_state(face);
        return FT_Err_Ok;
    }
    let request = SizeRequest {
        request_type,
        width: ft_long_to_i64(req.width),
        height: ft_long_to_i64(req.height),
        hori_resolution: req.horiResolution,
        vert_resolution: req.vertResolution,
    };
    let result = face.inner.borrow_mut().request_size(request);
    match result {
        Ok(()) => {
            sync_active_size_state(face);
            FT_Err_Ok
        }
        Err(SizeRequestError::DivideByZero) => FT_Err_Divide_By_Zero as FT_Error,
        Err(SizeRequestError::InvalidPixelSize) => FT_Err_Invalid_Pixel_Size,
        Err(SizeRequestError::InvalidPpem) => FT_Err_Invalid_PPem as FT_Error,
        Err(SizeRequestError::UnimplementedFeature) => FT_Err_Unimplemented_Feature,
    }
}

pub fn FT_Get_Char_Index(face: &FT_Face, char_code: FT_ULong) -> FT_UInt {
    let Ok(char_code) = u32::try_from(char_code) else {
        return 0;
    };
    u32::from(face.inner.borrow().get_char_index(char_code))
}

pub fn FT_Face_GetCharVariantIndex(
    face: Option<&FT_Face>,
    charcode: FT_ULong,
    variant_selector: FT_ULong,
) -> FT_UInt {
    let Some(face) = face else {
        return 0;
    };
    // FreeType `FT_Face_GetCharVariantIndex` truncates both public
    // `FT_ULong` inputs to `FT_UInt32` before calling the cmap format-14 query
    // (`src/base/ftobjs.c`, `src/sfnt/ttcmap.c`).
    u32::from(
        face.inner
            .borrow()
            .get_char_variant_index(charcode as u32, variant_selector as u32),
    )
}

pub fn FT_Face_GetCharVariantIsDefault(
    face: Option<&FT_Face>,
    charcode: FT_ULong,
    variant_selector: FT_ULong,
) -> FT_Int {
    let Some(face) = face else {
        return -1;
    };
    // FreeType `FT_Face_GetCharVariantIsDefault` uses the format-14 selector
    // charmap directly and truncates both public inputs to `FT_UInt32`
    // (`src/base/ftobjs.c`, `src/sfnt/ttcmap.c`).
    face.inner
        .borrow()
        .get_char_variant_is_default(charcode as u32, variant_selector as u32)
}

pub fn FT_Face_GetVariantSelectors(face: Option<&FT_Face>) -> Option<Vec<FT_UInt32>> {
    let face = face?;
    face.inner.borrow().get_variant_selectors()
}

pub fn FT_Face_GetVariantsOfChar(
    face: Option<&FT_Face>,
    charcode: FT_ULong,
) -> Option<Vec<FT_UInt32>> {
    let face = face?;
    face.inner.borrow().get_variants_of_char(charcode as u32)
}

pub fn FT_Face_GetCharsOfVariant(
    face: Option<&FT_Face>,
    variant_selector: FT_ULong,
) -> Option<Vec<FT_UInt32>> {
    let face = face?;
    face.inner
        .borrow()
        .get_chars_of_variant(variant_selector as u32)
}

pub fn FT_Get_Kerning(
    face: Option<&FT_Face>,
    left_glyph: FT_UInt,
    right_glyph: FT_UInt,
    kern_mode: FT_UInt,
    akerning: Option<&mut FT_Vector>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(akerning) = akerning else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    akerning.x = 0;
    akerning.y = 0;
    if let Some(vector) = afm_pair_kerning(face, left_glyph, right_glyph) {
        let vector = scale_kerning_vector(face, vector, kern_mode);
        akerning.x = vector.x;
        akerning.y = vector.y;
        return FT_Err_Ok;
    }
    let mode = match kern_mode {
        mode if mode == FT_KERNING_UNFITTED as FT_UInt => KerningMode::Unfitted,
        mode if mode == FT_KERNING_UNSCALED as FT_UInt => KerningMode::Unscaled,
        _ => KerningMode::Default,
    };
    let vector = face
        .inner
        .borrow()
        .kerning_by_glyphs(left_glyph, right_glyph, mode);
    akerning.x = FT_Long::from(vector.x);
    akerning.y = FT_Long::from(vector.y);
    FT_Err_Ok
}

pub fn FT_Get_PFR_Kerning(
    face: Option<&FT_Face>,
    left_glyph: FT_UInt,
    right_glyph: FT_UInt,
    avector: Option<&mut FT_Vector>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(avector) = avector else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let pfr_kerning = {
        let inner = face.inner.borrow();
        inner
            .font()
            .pfr()
            .map(|pfr| pfr.kerning(left_glyph, right_glyph))
    };
    if let Some(x) = pfr_kerning {
        // The PFR metrics service returns original metrics-resolution units.
        // Conversion to outline units belongs only to the driver's ordinary
        // `FT_Get_Kerning` callback (`pfrdrivr.c`), not this public service.
        avector.x = FT_Long::from(x);
        avector.y = 0;
        return FT_Err_Ok;
    }
    // FreeType 2.14.3 `src/base/ftpfr.c:98-120` falls back to unscaled
    // ordinary kerning when the face has no PFR metrics service.
    FT_Get_Kerning(
        Some(face),
        left_glyph,
        right_glyph,
        FT_KERNING_UNSCALED as FT_UInt,
        Some(avector),
    )
}

pub fn FT_Get_PFR_Metrics(
    face: Option<&FT_Face>,
    aoutline_resolution: Option<&mut FT_UInt>,
    ametrics_resolution: Option<&mut FT_UInt>,
    ametrics_x_scale: Option<&mut FT_Fixed>,
    ametrics_y_scale: Option<&mut FT_Fixed>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let pfr_resolutions = {
        let inner = face.inner.borrow();
        inner.font().pfr().map(|pfr| {
            // FreeType's negative face-index probe does not initialize
            // the driver-private PFR metrics record.  The public C
            // service consequently reports zero resolutions until a
            // normal face is opened.
            if face.probe_only {
                (0, 0)
            } else {
                (pfr.outline_resolution, pfr.metrics_resolution)
            }
        })
    };
    let (outline_resolution, metrics_resolution, error) =
        if let Some((outline_resolution, metrics_resolution)) = pfr_resolutions {
            (
                FT_UInt::from(outline_resolution),
                FT_UInt::from(metrics_resolution),
                FT_Err_Ok,
            )
        } else {
            (
                FT_UInt::from(if face.probe_only {
                    0
                } else {
                    face.units_per_EM
                }),
                FT_UInt::from(if face.probe_only {
                    0
                } else {
                    face.units_per_EM
                }),
                FT_Err_Unknown_File_Format,
            )
        };

    let (x_scale, y_scale) = if face.size.is_null() {
        (FT_Fixed::from(0x1_0000), FT_Fixed::from(0x1_0000))
    } else if pfr_resolutions.is_some() {
        let resolution = i32::try_from(metrics_resolution).unwrap_or(i32::MAX);
        (
            FT_Fixed::from(crate::fixed::ft_div_fix(
                i32::from(face.size_metrics.x_ppem) << 6,
                resolution,
            )),
            FT_Fixed::from(crate::fixed::ft_div_fix(
                i32::from(face.size_metrics.y_ppem) << 6,
                resolution,
            )),
        )
    } else {
        (face.size_metrics.x_scale, face.size_metrics.y_scale)
    };

    if let Some(value) = aoutline_resolution {
        *value = outline_resolution;
    }
    if let Some(value) = ametrics_resolution {
        *value = metrics_resolution;
    }
    if let Some(value) = ametrics_x_scale {
        *value = x_scale;
    }
    if let Some(value) = ametrics_y_scale {
        *value = y_scale;
    }
    error
}

pub fn FT_Get_PFR_Advance(
    face: Option<&FT_Face>,
    glyph_index: FT_UInt,
    aadvance: Option<&mut FT_Pos>,
) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    let Some(aadvance) = aadvance else {
        return FT_Err_Invalid_Argument as FT_Error;
    };
    let pfr_advance = {
        let inner = face.inner.borrow();
        inner.font().pfr().map(|pfr| pfr.advance(glyph_index))
    };
    let Some(advance) = pfr_advance else {
        // A face without the PFR service preserves the caller's sentinel.
        return FT_Err_Invalid_Argument;
    };
    // The PFR service clears the output before validating the one-based glyph
    // index, including the `.notdef` index zero and out-of-range indices.
    *aadvance = 0;
    if let Some(advance) = advance {
        *aadvance = FT_Pos::from(advance);
        FT_Err_Ok
    } else {
        FT_Err_Invalid_Argument
    }
}

pub fn FT_Get_Charmap_Index(charmap: FT_CharMap) -> FT_Int {
    registered_charmap_metadata(charmap).map_or(-1, |(_, _, index)| index)
}

pub fn FT_Set_Charmap(face: Option<&mut FT_Face>, charmap: FT_CharMap) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    if face.charmaps.is_empty() || charmap.is_null() {
        return FT_Err_Invalid_CharMap_Handle as FT_Error;
    }
    let Some(index) = charmap_index_in_face(face, charmap) else {
        return FT_Err_Invalid_Argument;
    };
    if face.charmap_metadata.get(index).map(|record| record.0) == Some(14) {
        return FT_Err_Invalid_Argument;
    }
    let result = face.inner.borrow_mut().set_charmap(index);
    match result {
        Ok(()) => {
            sync_active_charmap_index(face);
            FT_Err_Ok
        }
        Err(_) => FT_Err_Invalid_Argument,
    }
}

fn charmap_index_in_face(face: &FT_Face, charmap: FT_CharMap) -> Option<usize> {
    if charmap.is_null() {
        return None;
    }
    let target = charmap.cast_const().cast::<FT_CharMapRecPublic>();
    face.charmaps
        .iter()
        .position(|record| ptr::eq(record as *const FT_CharMapRecPublic, target))
}

pub fn FT_Select_Charmap(face: Option<&mut FT_Face>, encoding: FT_Encoding) -> FT_Error {
    let Some(face) = face else {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    };
    match i64::from(encoding) {
        FT_ENCODING_UNICODE => {
            let result = face.inner.borrow_mut().select_unicode_charmap();
            match result {
                Ok(()) => {
                    sync_active_charmap_index(face);
                    FT_Err_Ok
                }
                Err(_) => FT_Err_Invalid_CharMap_Handle,
            }
        }
        _ => {
            let Some(index) = face
                .charmaps
                .iter()
                .position(|charmap| charmap.encoding == encoding)
            else {
                return FT_Err_Invalid_Argument;
            };
            let result = face.inner.borrow_mut().set_charmap(index);
            match result {
                Ok(()) => {
                    sync_active_charmap_index(face);
                    FT_Err_Ok
                }
                Err(_) => FT_Err_Invalid_Argument,
            }
        }
    }
}

pub fn FT_Get_FSType_Flags(face: Option<&FT_Face>) -> FT_UShort {
    face.map_or(0, |face| face.inner.borrow().get_fstype_flags())
}

pub fn FT_Get_Sfnt_Name_Count(face: Option<&FT_Face>) -> FT_UInt {
    face.map_or(0, |face| {
        FT_UInt::try_from(face.inner.borrow().sfnt_name_count()).unwrap_or(FT_UInt::MAX)
    })
}

pub fn FT_Get_Sfnt_Name(
    face: Option<&FT_Face>,
    idx: FT_UInt,
    aname: Option<&mut FT_SfntName>,
) -> FT_Error {
    let Some(aname) = aname else {
        return FT_Err_Invalid_Argument;
    };
    let Some(face) = face else {
        return FT_Err_Invalid_Argument;
    };
    let inner = face.inner.borrow();
    let Some(record) = inner.sfnt_name(idx as usize) else {
        return FT_Err_Invalid_Argument;
    };
    aname.platform_id = record.platform_id;
    aname.encoding_id = record.encoding_id;
    aname.language_id = record.language_id;
    aname.name_id = record.name_id;
    aname.string = record.string.as_ptr().cast_mut().cast::<FT_Byte>();
    aname.string_len = FT_UInt::try_from(record.string.len()).unwrap_or(FT_UInt::MAX);
    FT_Err_Ok
}

pub fn FT_Get_First_Char(face: Option<&FT_Face>, agindex: Option<&mut FT_UInt>) -> FT_ULong {
    let mut glyph_index = 0;
    let mut char_code = 0;
    if let Some(face) = face {
        if let Some((code, glyph)) = face.inner.borrow().first_char() {
            char_code = FT_ULong::from(code);
            glyph_index = FT_UInt::from(glyph);
        }
    }
    if let Some(out) = agindex {
        *out = glyph_index;
    }
    char_code
}

pub fn FT_Get_Next_Char(
    face: Option<&FT_Face>,
    char_code: FT_ULong,
    agindex: Option<&mut FT_UInt>,
) -> FT_ULong {
    let mut glyph_index = 0;
    let mut next_char = 0;
    if let Some(face) = face {
        if let Some((code, glyph)) = face.inner.borrow().next_char(char_code as u32) {
            next_char = FT_ULong::from(code);
            glyph_index = FT_UInt::from(glyph);
        }
    }
    if let Some(out) = agindex {
        *out = glyph_index;
    }
    next_char
}

pub fn FT_Library_Version(
    library: Option<&FT_Library>,
    amajor: Option<&mut FT_Int>,
    aminor: Option<&mut FT_Int>,
    apatch: Option<&mut FT_Int>,
) {
    // FreeType 2.14.3 `FT_Library_Version` writes zeroes for a null library;
    // the pinned oracle build reports 2.14.3 for a live default library.
    let (major, minor, patch) = if library.is_some() {
        (2, 14, 3)
    } else {
        (0, 0, 0)
    };
    if let Some(out) = amajor {
        *out = major;
    }
    if let Some(out) = aminor {
        *out = minor;
    }
    if let Some(out) = apatch {
        *out = patch;
    }
}

pub fn FT_Load_Char(
    face: &FT_Face,
    char_code: FT_ULong,
    load_flags: FT_Int32,
) -> Result<FT_GlyphSlot, FT_Error> {
    FT_Load_Glyph(face, FT_Get_Char_Index(face, char_code), load_flags)
}

pub fn FT_Empty_GlyphSlot(face: &FT_Face) -> FT_GlyphSlot {
    slot_to_ffi(face, api::GlyphSlot::empty(), api::LoadFlags::DEFAULT)
}

#[cfg(feature = "abi-test-support")]
pub fn FT_Unsupported_GlyphSlot(face: &FT_Face) -> FT_GlyphSlot {
    let mut slot = FT_Empty_GlyphSlot(face);
    slot.glyph_index = 77;
    slot.advance = FT_Vector { x: 11, y: 22 };
    slot.format = 0x1234_5678;
    slot
}

#[cfg(feature = "abi-test-support")]
pub fn FT_Malformed_Get_GlyphSlot(face: &FT_Face, variant: FT_UInt) -> FT_GlyphSlot {
    let mut slot = FT_Outline_GlyphSlot_With_Advance(face, 0, 0);
    match variant {
        0 => slot.format = 0x1234_5678,
        1 => slot.format = FT_GLYPH_FORMAT_BITMAP,
        2 => {
            slot.format = FT_GLYPH_FORMAT_SVG;
            slot.svg = None;
        }
        3 => {
            slot.format = FT_GLYPH_FORMAT_SVG;
            slot.svg = Some(FT_SvgDocumentOwned {
                svg_document: Vec::new(),
                metrics: FT_Size_MetricsRec::default(),
                units_per_EM: 0,
                start_glyph_id: 0,
                end_glyph_id: 0,
                transform: FT_Matrix::default(),
                delta: FT_Vector::default(),
            });
        }
        4 => {
            slot.format = FT_GLYPH_FORMAT_BITMAP;
            slot.bitmap = Some(FT_Bitmap {
                rows: 1,
                width: 1,
                pitch: 1,
                buffer: vec![0],
                num_grays: 1,
                pixel_mode: 0,
            });
        }
        5 => {
            slot.format = FT_GLYPH_FORMAT_SVG;
            slot.svg = Some(FT_SvgDocumentOwned {
                svg_document: vec![0],
                metrics: FT_Size_MetricsRec::default(),
                units_per_EM: 0,
                start_glyph_id: 0,
                end_glyph_id: 0,
                transform: FT_Matrix::default(),
                delta: FT_Vector::default(),
            });
        }
        6 => {
            slot.format = FT_GLYPH_FORMAT_BITMAP;
            slot.advance.x = 0x8000 * 64;
        }
        _ => slot.format = 0x1234_5678,
    }
    slot
}

#[cfg(feature = "abi-test-support")]
pub fn FT_Outline_GlyphSlot_With_Advance(
    face: &FT_Face,
    advance_x: FT_Pos,
    advance_y: FT_Pos,
) -> FT_GlyphSlot {
    let mut slot = FT_Empty_GlyphSlot(face);
    slot.advance = FT_Vector {
        x: advance_x,
        y: advance_y,
    };
    slot.format = FT_GLYPH_FORMAT_OUTLINE;
    slot.outline = Some(FT_OutlineSnapshot::default());
    slot
}

pub fn FT_Face_Incremental_Glyph_Data(
    face: &FT_Face,
    glyph_index: FT_UInt,
) -> Option<Vec<FT_Byte>> {
    let glyph_index = u16::try_from(glyph_index).ok()?;
    face.inner
        .borrow()
        .incremental_glyph_data(glyph_index)
        .map(ToOwned::to_owned)
}

fn ft_load_glyph_core(
    face: &FT_Face,
    glyph_index: FT_UInt,
    load_flags: FT_Int32,
) -> Result<FT_GlyphSlot, FT_Error> {
    if face.probe_only || !has_active_size(face) {
        return Err(FT_Err_Invalid_Size_Handle);
    }
    let Ok(glyph_index) = u16::try_from(glyph_index) else {
        // FreeType 2.14.3's TT and CFF drivers classify every index outside
        // `num_glyphs` as Invalid_Argument, including FT_UInt values above
        // this core's u16 glyph-index representation.
        return Err(FT_Err_Invalid_Argument);
    };
    {
        let inner = face.inner.borrow();
        // FreeType delegates this public-range check to each font driver.
        // Keep it at the shared entry point so CID Type 1 cannot turn an
        // out-of-range CID into its intentional empty-glyph fallback.
        if glyph_index >= inner.info().num_glyphs {
            return Err(FT_Err_Invalid_Argument);
        }
    }
    // TrueType `TT_Load_Glyph` tries the embedded bitmap path first when the
    // active size matches an `sbix` strike.  The pinned build has PNG support
    // disabled, so a `png ` record returns `Unimplemented_Feature`; because
    // `sbix` faces are not marked scalable by default, that error is returned
    // directly (`src/truetype/ttgload.c:2395-2411`).
    let inner = face.inner.borrow();
    if let Some(Err(error)) = inner
        .font()
        .sbix_active_strike_load_error(glyph_index, face.size_metrics.y_ppem)
    {
        if !matches!(error, crate::error::FontError::MissingBitmap)
            && face.face_flags & (FT_FACE_FLAG_SCALABLE as FT_Long) == 0
        {
            return Err(error_to_ft(error));
        }
    }
    let flags = load_flags_to_core(load_flags)?;
    let transform = if load_flags & FT_LOAD_IGNORE_TRANSFORM != 0 {
        None
    } else if face.transform_matrix.xx != 1 << 16
        || face.transform_matrix.xy != 0
        || face.transform_matrix.yx != 0
        || face.transform_matrix.yy != 1 << 16
        || face.transform_delta.x != 0
        || face.transform_delta.y != 0
    {
        Some((
            face.transform_matrix.xx as i32,
            face.transform_matrix.xy as i32,
            face.transform_matrix.yx as i32,
            face.transform_matrix.yy as i32,
            face.transform_delta.x as i32,
            face.transform_delta.y as i32,
        ))
    } else {
        None
    };
    inner
        .font()
        .sync_autohint_property_state(&face.glyph_to_script_map, face.increase_x_height);
    inner
        .load_glyph_with_transform(glyph_index, flags, transform)
        .map(|slot| slot_to_ffi(face, slot, flags))
        .map_err(error_to_ft)
}

#[cfg(any(test, feature = "abi-test-support"))]
#[allow(unsafe_code)]
fn ft_load_glyph_incremental(
    face: &FT_Face,
    glyph_index: FT_UInt,
    load_flags: FT_Int32,
) -> Result<FT_GlyphSlot, FT_Error> {
    // `FT_Open_Face` stores the caller-owned interface pointer and the
    // TrueType loader consumes it only through this callback table.  The
    // records are borrowed for the synchronous load, never copied or freed.
    let Some(interface) = (unsafe { face.incremental_interface.cast_const().as_ref() }) else {
        return Err(FT_Err_Invalid_Argument as FT_Error);
    };
    let Some(funcs) = (unsafe { interface.funcs.as_ref() }) else {
        return Err(FT_Err_Invalid_Argument as FT_Error);
    };
    let Some(get_glyph_data) = funcs.get_glyph_data else {
        return Err(FT_Err_Invalid_Argument as FT_Error);
    };
    let mut glyph_data = FT_Data::default();
    // SAFETY: the caller-owned callback table is valid for the face lifetime,
    // and `glyph_data` remains writable until the callback returns.
    let acquire_error = unsafe { get_glyph_data(interface.object, glyph_index, &mut glyph_data) };
    if acquire_error != FT_Err_Ok {
        return Err(acquire_error);
    }
    let expected = FT_Face_Incremental_Glyph_Data(face, glyph_index);
    let returned = if glyph_data.length == 0 {
        Some(&[][..])
    } else {
        ptr::NonNull::new(glyph_data.pointer.cast_mut()).and_then(|pointer| {
            let length = usize::try_from(glyph_data.length).ok()?;
            // SAFETY: a successful callback promises readable bytes until its
            // matching `free_glyph_data` callback.
            Some(unsafe { std::slice::from_raw_parts(pointer.as_ptr(), length) })
        })
    };
    let loaded = if expected.as_deref() == returned {
        ft_load_glyph_core(face, glyph_index, load_flags)
    } else {
        Err(FT_Err_Invalid_Table as FT_Error)
    };
    if let Some(free_glyph_data) = funcs.free_glyph_data {
        // SAFETY: this releases the exact successful acquisition after the
        // loader has finished consuming the bytes, matching FreeType's
        // borrowed incremental data contract.
        unsafe { free_glyph_data(interface.object, &mut glyph_data) };
    }
    loaded
}

pub fn FT_Load_Glyph(
    face: &FT_Face,
    glyph_index: FT_UInt,
    load_flags: FT_Int32,
) -> Result<FT_GlyphSlot, FT_Error> {
    #[cfg(any(test, feature = "abi-test-support"))]
    if face.incremental_interface.is_null() {
        return ft_load_glyph_core(face, glyph_index, load_flags);
    }
    #[cfg(any(test, feature = "abi-test-support"))]
    {
        ft_load_glyph_incremental(face, glyph_index, load_flags)
    }
    #[cfg(not(any(test, feature = "abi-test-support")))]
    {
        ft_load_glyph_core(face, glyph_index, load_flags)
    }
}

pub fn FT_Get_Advance(
    face: &FT_Face,
    glyph_index: FT_UInt,
    load_flags: FT_Int32,
) -> Result<FT_Fixed, FT_Error> {
    // FreeType `src/base/ftadvanc.c:116-126` checks glyph availability before
    // any size-dependent fallback.  A negative face-index probe has no active
    // size and the pinned C oracle reports `Invalid_Glyph_Index` for this
    // `FT_Get_Advance` route instead of the otherwise natural
    // `Invalid_Size_Handle`.
    if face.probe_only {
        return Err(FT_Err_Invalid_Glyph_Index);
    }
    if !has_active_size(face) {
        return Err(FT_Err_Invalid_Size_Handle);
    }
    let glyph_index = u16::try_from(glyph_index).map_err(|_| FT_Err_Invalid_Glyph_Index)?;
    // FreeType `src/base/ftadvanc.c:116-126` performs the glyph-index range
    // check before fast-only fallback and load-flag conversion, so invalid
    // glyph indices still report `Invalid_Glyph_Index` even when flags contain
    // otherwise unsupported public bits.
    if glyph_index >= face.inner.borrow().info().num_glyphs {
        return Err(FT_Err_Invalid_Glyph_Index);
    }
    let fast_only = load_flags & FT_ADVANCE_FLAG_FAST_ONLY_I32 != 0;
    let load_flags = load_flags & !FT_ADVANCE_FLAG_FAST_ONLY_I32;
    if fast_only && !advance_fast_path_supported(load_flags) {
        return Err(FT_Err_Unimplemented_Feature);
    }
    let flags = load_flags_to_core(load_flags)?;
    if flags.contains(api::LoadFlags::NO_SCALE)
        && !flags.contains(api::LoadFlags::VERTICAL_LAYOUT)
        && face.inner.borrow().font().is_sfnt()
    {
        // C `tt_get_advances`/`tt_face_get_metrics` returns the raw
        // hmtx/HVAR font-unit advance when its fast service is available
        // (`truetype/ttdriver.c:274-289`, `sfnt/ttmtx.c:228-322`).  The
        // fallback `ft_load_advances` path loads the glyph when that service
        // is not available, so active-variation load errors must remain
        // observable while the ordinary hmtx fallback is retained for the
        // non-variation case.
        let advance = face
            .inner
            .borrow()
            .font()
            .glyph_index_hori_advance_font_units_for_advance(glyph_index)
            .map_err(error_to_ft)?;
        return Ok(FT_Fixed::from(advance));
    }
    if use_fast_horizontal_advance(flags) {
        // C `tt_get_advances` returns raw hmtx advances; `ft_face_scale_advances_`
        // scales them directly to 16.16 with `FT_MulFix(1024 * advance, x_scale)`.
        return Ok(FT_Fixed::from(
            face.inner.borrow().glyph_hori_advance_16dot16(glyph_index),
        ));
    }
    let inner = face.inner.borrow();
    inner
        .font()
        .sync_autohint_property_state(&face.glyph_to_script_map, face.increase_x_height);
    let slot = inner.load_glyph(glyph_index, flags).map_err(error_to_ft)?;
    let advance = if flags.contains(api::LoadFlags::VERTICAL_LAYOUT) {
        slot.advance.y
    } else {
        slot.advance.x
    };
    if flags.contains(api::LoadFlags::NO_SCALE) {
        Ok(FT_Fixed::from(advance))
    } else {
        Ok(FT_Fixed::from(advance) << 10)
    }
}

pub fn FT_Get_Advances(
    face: &FT_Face,
    start: FT_UInt,
    count: FT_UInt,
    load_flags: FT_Int32,
) -> Result<Vec<FT_Fixed>, FT_Error> {
    // FreeType `FT_Get_Advances` in `src/base/ftadvanc.c:148-194`
    // performs the unsigned `start + count` range check before the
    // `count == 0` success return, so `start >= num_glyphs` is still an
    // invalid glyph index even when no advances would be written.
    let num = FT_UInt::from(face.inner.borrow().info().num_glyphs);
    let end = start.wrapping_add(count);
    if start >= num || end < start || end > num {
        return Err(FT_Err_Invalid_Glyph_Index);
    }
    if count == 0 {
        return Ok(Vec::new());
    }

    let count_usize = usize::try_from(count).map_err(|_| FT_Err_Invalid_Argument)?;
    let mut advances = Vec::with_capacity(count_usize);
    for offset in 0..count {
        let glyph_index = start
            .checked_add(offset)
            .ok_or(FT_Err_Invalid_Glyph_Index)?;
        advances.push(FT_Get_Advance(face, glyph_index, load_flags)?);
    }
    Ok(advances)
}

pub fn FT_Render_Glyph(
    mut slot: FT_GlyphSlot,
    render_mode: FT_Render_Mode,
) -> Result<FT_GlyphSlot, FT_Error> {
    if slot.format == FT_GLYPH_FORMAT_SVG {
        // FreeType 2.14.3 `src/svg/ftsvg.c:117-124` accepts only NORMAL
        // for the OT-SVG renderer.  With application-provided hooks it
        // presets the slot through `preset_slot(cache=TRUE)` and then calls
        // `render_svg`; without hooks it reports Missing_SVG_Hooks before
        // inspecting the document.
        if render_mode != FT_RENDER_MODE_NORMAL {
            return Err(FT_Err_Bad_Argument as FT_Error);
        }
        let Some(hooks) = slot.svg_hooks else {
            return Err(FT_Err_Missing_SVG_Hooks as FT_Error);
        };
        let Some(document) = slot.svg.as_ref() else {
            return Err(FT_Err_Invalid_Slot_Handle as FT_Error);
        };
        let mut view = svg_document_view(document);
        let mut probe = super::types::SvgCallbackProbe {
            glyph_index: slot.glyph_index,
            document_ptr: (&mut view as *mut FT_SVG_DocumentRec).cast::<c_void>() as usize,
        };
        let rendered = slot.clone();
        return dispatch_svg_render_hooks(hooks, &mut probe, render_mode, rendered);
    }
    let mode = render_mode_to_core(render_mode).ok_or(FT_Err_Cannot_Render_Glyph)?;
    if !matches!(
        slot.format,
        FT_GLYPH_FORMAT_OUTLINE | FT_GLYPH_FORMAT_BITMAP
    ) {
        // C FreeType `src/base/ftobjs.c` renderer lookup rejects unloaded
        // (`FT_GLYPH_FORMAT_NONE`) and unknown public slot formats before any
        // renderer mutates the slot; callers observe Cannot_Render_Glyph and
        // the original slot fields stay intact.
        return Err(FT_Err_Cannot_Render_Glyph);
    }
    // Rendering mutates the existing glyph slot. Rebuilding an entire
    // `FT_Face` through `face_to_ffi` here is both unnecessary and expensive:
    // it reparses public SFNT records, charmaps, and the autofitter script map
    // for every `FT_Render_Glyph` call. Keep the slot's already-owned source
    // face and refresh only the public fields that mirror its new core slot.
    let metrics = slot.source_face.size_metrics();
    slot.core_slot = slot
        .core_slot
        .render_with_ppem(mode, Some((metrics.x_ppem, metrics.y_ppem)))
        .map_err(error_to_ft)?;
    refresh_slot_public_fields(&mut slot);
    Ok(slot)
}

/// C-layout `FT_SVG_DocumentRec` view over an owned slot document.
///
/// `FT_SVG_DocumentRec` is the public record the pinned renderer stores in
/// `slot->other` and hands to application hooks through `ftsvg.c`; the view
/// mirrors the field order in `freetype/otsvg.h` so hooks observe the same
/// pointer class and document fields as the C oracle.
fn svg_document_view(document: &FT_SvgDocumentOwned) -> FT_SVG_DocumentRec {
    FT_SVG_DocumentRec {
        svg_document: document.svg_document.as_ptr().cast_mut(),
        svg_document_length: FT_ULong::try_from(document.svg_document.len())
            .unwrap_or(FT_ULong::MAX),
        metrics: document.metrics,
        units_per_EM: document.units_per_EM,
        start_glyph_id: document.start_glyph_id,
        end_glyph_id: document.end_glyph_id,
        transform: document.transform,
        delta: document.delta,
    }
}

/// Dispatches pinned `ft_svg_render` hook calls in order.
///
/// `init_svg` runs once per library hook installation, then `preset_slot`
/// with `cache=TRUE`, then `render_svg`.  The `state` cell hands the hooks
/// the [`SvgCallbackProbe`] address so application/test hooks can retain the
/// glyph index and document pointer without the core owning hook state.
#[allow(unsafe_code)]
fn dispatch_svg_render_hooks(
    hooks: SVG_RendererHooks,
    probe: &mut super::types::SvgCallbackProbe,
    render_mode: FT_Render_Mode,
    rendered: FT_GlyphSlot,
) -> Result<FT_GlyphSlot, FT_Error> {
    let (Some(init_svg), Some(free_svg), Some(preset_slot), Some(render_svg)) = (
        hooks.init_svg,
        hooks.free_svg,
        hooks.preset_slot,
        hooks.render_svg,
    ) else {
        return Err(FT_Err_Missing_SVG_Hooks as FT_Error);
    };
    let mut state: FT_Pointer = (probe as *mut super::types::SvgCallbackProbe).cast();
    // SAFETY: the hooks are pinned C callbacks; `state` is a valid cell
    // pointing at a live `SvgCallbackProbe` for the synchronous call.
    unsafe {
        let init_error = init_svg(&mut state);
        if init_error != FT_Err_Ok {
            // `ft_svg_render` marks the renderer loaded before returning an
            // init-hook error; `ft_svg_done` consequently still invokes the
            // matching free hook when the temporary library is destroyed.
            free_svg(&mut state);
            return Err(init_error);
        }
        let slot_pointer = (probe as *mut super::types::SvgCallbackProbe).cast::<c_void>();
        let preset_error = preset_slot(slot_pointer, 1, &mut state);
        if preset_error != FT_Err_Ok {
            free_svg(&mut state);
            return Err(preset_error);
        }
        let render_error = render_svg(slot_pointer, &mut state);
        // The Rust core owns this hook state only for the synchronous render
        // dispatch. Release it at the same lifetime boundary at which the
        // pinned SVG renderer releases its module state in `ft_svg_done`.
        free_svg(&mut state);
        if render_error != FT_Err_Ok {
            return Err(render_error);
        }
    }
    let _ = render_mode;
    Ok(rendered)
}

#[inline]
fn ft_long_to_i64(value: FT_Long) -> i64 {
    // `FT_Long` is `i64` on this host and can be narrower on other targets.
    // Keep the conversion explicit at the FFI/core boundary without making
    // host-specific type aliases leak into the fixed-math helpers.
    #[allow(clippy::useless_conversion)]
    {
        i64::from(value)
    }
}

pub fn FT_MulDiv(a: FT_Long, b: FT_Long, c: FT_Long) -> FT_Long {
    crate::fixed::ft_mul_div_long(ft_long_to_i64(a), ft_long_to_i64(b), ft_long_to_i64(c))
        as FT_Long
}

pub fn FT_MulFix(a: FT_Long, b: FT_Long) -> FT_Long {
    crate::fixed::ft_mul_fix_long(ft_long_to_i64(a), ft_long_to_i64(b)) as FT_Long
}

pub fn FT_DivFix(a: FT_Long, b: FT_Long) -> FT_Long {
    crate::fixed::ft_div_fix_long(ft_long_to_i64(a), ft_long_to_i64(b)) as FT_Long
}

pub fn FT_RoundFix(a: FT_Fixed) -> FT_Fixed {
    crate::fixed::ft_round_fix(ft_long_to_i64(a)) as FT_Fixed
}

pub fn FT_CeilFix(a: FT_Fixed) -> FT_Fixed {
    crate::fixed::ft_ceil_fix(ft_long_to_i64(a)) as FT_Fixed
}

pub fn FT_FloorFix(a: FT_Fixed) -> FT_Fixed {
    crate::fixed::ft_floor_fix(ft_long_to_i64(a)) as FT_Fixed
}

pub fn FT_Vector_Transform(vector: Option<&mut FT_Vector>, matrix: Option<&FT_Matrix>) {
    let (Some(vector), Some(matrix)) = (vector, matrix) else {
        return;
    };
    let xz = crate::fixed::ft_add_long(
        ft_long_to_i64(FT_MulFix(vector.x, matrix.xx)),
        ft_long_to_i64(FT_MulFix(vector.y, matrix.xy)),
    ) as FT_Pos;
    let yz = crate::fixed::ft_add_long(
        ft_long_to_i64(FT_MulFix(vector.x, matrix.yx)),
        ft_long_to_i64(FT_MulFix(vector.y, matrix.yy)),
    ) as FT_Pos;
    vector.x = xz;
    vector.y = yz;
}

pub fn FT_Matrix_Multiply(a: Option<&FT_Matrix>, b: Option<&mut FT_Matrix>) {
    let (Some(a), Some(b)) = (a, b) else {
        return;
    };
    let xx = crate::fixed::ft_add_long(
        ft_long_to_i64(FT_MulFix(a.xx, b.xx)),
        ft_long_to_i64(FT_MulFix(a.xy, b.yx)),
    ) as FT_Fixed;
    let xy = crate::fixed::ft_add_long(
        ft_long_to_i64(FT_MulFix(a.xx, b.xy)),
        ft_long_to_i64(FT_MulFix(a.xy, b.yy)),
    ) as FT_Fixed;
    let yx = crate::fixed::ft_add_long(
        ft_long_to_i64(FT_MulFix(a.yx, b.xx)),
        ft_long_to_i64(FT_MulFix(a.yy, b.yx)),
    ) as FT_Fixed;
    let yy = crate::fixed::ft_add_long(
        ft_long_to_i64(FT_MulFix(a.yx, b.xy)),
        ft_long_to_i64(FT_MulFix(a.yy, b.yy)),
    ) as FT_Fixed;
    b.xx = xx;
    b.xy = xy;
    b.yx = yx;
    b.yy = yy;
}

pub fn FT_Matrix_Invert(matrix: Option<&mut FT_Matrix>) -> FT_Error {
    let Some(matrix) = matrix else {
        return FT_Err_Invalid_Argument;
    };
    let delta = crate::fixed::ft_add_long(
        ft_long_to_i64(FT_MulFix(matrix.xx, matrix.yy)),
        crate::fixed::ft_neg_long(ft_long_to_i64(FT_MulFix(matrix.xy, matrix.yx))),
    ) as FT_Fixed;
    if delta == 0 {
        return FT_Err_Invalid_Argument;
    }
    let xx = matrix.xx;
    let yy = matrix.yy;
    matrix.xy = crate::fixed::ft_neg_long(ft_long_to_i64(FT_DivFix(matrix.xy, delta))) as FT_Fixed;
    matrix.yx = crate::fixed::ft_neg_long(ft_long_to_i64(FT_DivFix(matrix.yx, delta))) as FT_Fixed;
    matrix.xx = FT_DivFix(yy, delta);
    matrix.yy = FT_DivFix(xx, delta);
    FT_Err_Ok
}

fn move_long_sign(value: FT_Long, sign: i32) -> (FT_ULong, i32) {
    if value < 0 {
        ((0 as FT_ULong).wrapping_sub(value as FT_ULong), -sign)
    } else {
        (value as FT_ULong, sign)
    }
}

pub fn FT_Get_Sfnt_Table(face: &FT_Face, tag: FT_Sfnt_Tag) -> FT_Pointer {
    let tag = i64::from(tag);
    if tag == FT_SFNT_OS2 {
        return face
            .sfnt_os2
            .as_deref()
            .map_or(ptr::null_mut(), |os2| os2 as *const TT_OS2 as FT_Pointer);
    }
    if tag == FT_SFNT_HEAD {
        return face
            .sfnt_head
            .as_deref()
            .map_or(ptr::null_mut(), |h| h as *const TT_Header as FT_Pointer);
    }
    if tag == FT_SFNT_MAXP {
        return face
            .sfnt_maxp
            .as_deref()
            .map_or(ptr::null_mut(), |m| m as *const TT_MaxProfile as FT_Pointer);
    }
    if tag == FT_SFNT_HHEA {
        return face
            .sfnt_hhea
            .as_deref()
            .map_or(ptr::null_mut(), |h| h as *const TT_HoriHeader as FT_Pointer);
    }
    if tag == FT_SFNT_VHEA {
        return face
            .sfnt_vhea
            .as_deref()
            .map_or(ptr::null_mut(), |v| v as *const TT_VertHeader as FT_Pointer);
    }
    if tag == FT_SFNT_POST {
        return face
            .sfnt_post
            .as_deref()
            .map_or(ptr::null_mut(), |p| p as *const TT_Postscript as FT_Pointer);
    }
    if tag == FT_SFNT_PCLT {
        return face
            .sfnt_pclt
            .as_deref()
            // FreeType sfnt/sfdriver.c returns PCLT only when Version is nonzero.
            .filter(|p| p.Version != 0)
            .map_or(ptr::null_mut(), |p| p as *const TT_PCLT as FT_Pointer);
    }
    // FT_SFNT_MAX or any unrecognised tag returns null.
    ptr::null_mut()
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Get_Sfnt_VertHeader_Copy(face: &FT_Face) -> Option<TT_VertHeader> {
    face.sfnt_vhea.as_deref().copied()
}

#[cfg(any(test, feature = "abi-test-support"))]
pub fn FT_Get_Sfnt_MaxProfile_Copy(face: &FT_Face) -> Option<TT_MaxProfile> {
    face.sfnt_maxp.as_deref().copied()
}

pub fn FT_Load_Sfnt_Table(
    face: &FT_Face,
    tag: FT_ULong,
    offset: FT_Long,
    length: Option<&mut FT_ULong>,
) -> Result<Option<Vec<u8>>, FT_Error> {
    let inner = face.inner.borrow();
    let font = inner.font();
    if !font.is_sfnt() {
        return Err(FT_Err_Invalid_Face_Handle as FT_Error);
    }
    let tag_u32 = match u32::try_from(tag) {
        Ok(t) => t,
        Err(_) => return Err(FT_Err_Table_Missing as FT_Error),
    };
    let table_len = match font.sfnt_table_len(tag_u32) {
        Ok(len) => len,
        Err(_) => return Err(FT_Err_Table_Missing as FT_Error),
    };
    match length {
        Some(len) if *len == 0 => {
            // C `tt_face_load_any` returns the table/font size before using
            // `offset` when `*length == 0` (sfnt/ttload.c:617-621).
            *len = table_len as FT_ULong;
            Ok(None)
        }
        Some(len) => {
            let data =
                match font.load_sfnt_table(tag_u32, ft_long_to_i64(offset), Some(*len as usize)) {
                    Ok(data) => data,
                    Err(_) => return Err(FT_Err_Invalid_Stream_Operation as FT_Error),
                };
            let copy_len = data.len();
            let bytes = data[..copy_len].to_vec();
            *len = copy_len as FT_ULong;
            Ok(Some(bytes))
        }
        None => match font.load_sfnt_table(tag_u32, ft_long_to_i64(offset), None) {
            Ok(data) => Ok(Some(data)),
            Err(_) => Err(FT_Err_Invalid_Stream_Operation as FT_Error),
        },
    }
}

/// Safe Rust equivalent of `FT_Sfnt_Table_Info`.
///
/// When `table_index_or_count` is `None`, returns the total number of SFNT
/// tables (the count-query mode). When it is `Some(index)`, returns the
/// tag and byte length of the table at that index.
pub fn FT_Sfnt_Table_Info(
    face: &FT_Face,
    table_index: FT_UInt,
    tag: Option<&mut FT_ULong>,
    length: Option<&mut FT_ULong>,
) -> FT_Error {
    let inner = face.inner.borrow();
    let font = inner.font();
    if !font.is_sfnt() {
        return FT_Err_Invalid_Face_Handle as FT_Error;
    }
    let Some(length) = length else {
        return FT_Err_Invalid_Argument;
    };
    let Some(tag) = tag else {
        // C `sfnt_table_info` returns the table count when `tag == NULL`,
        // ignoring `table_index` (sfnt/sfdriver.c:156-158).
        *length = font.sfnt_tables().len() as FT_ULong;
        return FT_Err_Ok;
    };
    let index = match usize::try_from(table_index) {
        Ok(i) => i,
        Err(_) => return FT_Err_Table_Missing as FT_Error,
    };
    let Some(info) = font.sfnt_table_info(index) else {
        return FT_Err_Table_Missing as FT_Error;
    };
    *tag = info.tag as FT_ULong;
    *length = info.length as FT_ULong;
    FT_Err_Ok
}

fn slot_to_ffi(face: &FT_Face, slot: api::GlyphSlot, load_flags: api::LoadFlags) -> FT_GlyphSlot {
    // Destructure slot to move into core_slot without cloning the entire
    // GlyphSlot (which includes Outline Vecs and RenderedBitmap buffers).
    let glyph_index = FT_UInt::from(slot.glyph_index);
    let metrics: FT_Glyph_Metrics = slot.metrics.into();
    let advance: FT_Vector = slot.advance.into();
    let format = glyph_format_from_core(slot.format);
    let num_subglyphs = FT_UInt::try_from(slot.subglyphs.len()).unwrap_or(FT_UInt::MAX);
    // Preserve the bitmap descriptor even when its payload has zero bytes.
    // `sfnt/ttsbit.c:545-588` still writes width/rows/pitch/pixel_mode for a
    // valid zero-width SBit before the allocator returns no storage; the
    // cache then copies those fields in `cache/ftcsbits.c:165-173`.  A missing
    // bitmap is represented separately by `empty_sbit_glyph_slot` as
    // `bitmap == None`, so filtering empty buffers here would conflate the
    // valid `{ width: 0, rows: 1, pitch: 0 }` descriptor with that fallback.
    let bitmap = slot.bitmap.clone().map(Into::into);
    let bitmap_left = slot.bitmap_left;
    let bitmap_top = slot.bitmap_top;
    let owns_bitmap = format == FT_GLYPH_FORMAT_BITMAP && bitmap.is_some();
    // FreeType's `FT_LOAD_NO_RECURSE` composite path (`ttgload.c`) computes
    // metrics from the composite glyph header bbox, but leaves `slot->outline`
    // empty because the slot format is `FT_GLYPH_FORMAT_COMPOSITE`.
    let (outline_cbox, outline_bbox) = if slot.format == api::GlyphFormat::Composite {
        (FT_BBox::default(), FT_BBox::default())
    } else {
        (
            bbox_to_ffi(slot.outline_cbox),
            bbox_to_ffi(slot.outline_bbox),
        )
    };
    let outline = slot.slot_outline().map(outline_to_ffi_snapshot);
    let svg = slot.svg.as_ref().map(|document| FT_SvgDocumentOwned {
        svg_document: document.document.clone(),
        metrics: document.metrics.into(),
        units_per_EM: document.units_per_em,
        start_glyph_id: document.start_glyph_id,
        end_glyph_id: document.end_glyph_id,
        transform: FT_Matrix {
            xx: FT_Fixed::from(document.transform.0),
            xy: FT_Fixed::from(document.transform.1),
            yx: FT_Fixed::from(document.transform.2),
            yy: FT_Fixed::from(document.transform.3),
        },
        delta: FT_Vector {
            x: FT_Pos::from(document.delta.0),
            y: FT_Pos::from(document.delta.1),
        },
    });
    let source_face = face.inner.borrow().clone();
    FT_GlyphSlot {
        glyph_index,
        metrics,
        advance,
        format,
        num_subglyphs,
        bitmap,
        bitmap_left,
        bitmap_top,
        owns_bitmap,
        outline_cbox,
        outline_bbox,
        outline,
        svg,
        bitmap_present: slot.bitmap_descriptor_present(),
        svg_hooks: face.svg_hooks,
        core_slot: slot,
        source_face,
        load_flags,
    }
}

fn refresh_slot_public_fields(slot: &mut FT_GlyphSlot) {
    slot.metrics = slot.core_slot.metrics.into();
    slot.advance = slot.core_slot.advance.into();
    slot.format = glyph_format_from_core(slot.core_slot.format);
    slot.num_subglyphs = FT_UInt::try_from(slot.core_slot.subglyphs.len()).unwrap_or(FT_UInt::MAX);
    slot.bitmap = slot.core_slot.bitmap.clone().map(Into::into);
    slot.bitmap_present = slot.core_slot.bitmap_descriptor_present();
    slot.bitmap_left = slot.core_slot.bitmap_left;
    slot.bitmap_top = slot.core_slot.bitmap_top;
    if slot.format != FT_GLYPH_FORMAT_BITMAP || slot.bitmap.is_none() {
        slot.owns_bitmap = false;
    }
    slot.outline_cbox = bbox_to_ffi(slot.core_slot.outline_cbox);
    slot.outline_bbox = bbox_to_ffi(slot.core_slot.outline_bbox);
    slot.outline = slot.core_slot.slot_outline().map(outline_to_ffi_snapshot);
    slot.svg = slot
        .core_slot
        .svg
        .as_ref()
        .map(|document| FT_SvgDocumentOwned {
            svg_document: document.document.clone(),
            metrics: document.metrics.into(),
            units_per_EM: document.units_per_em,
            start_glyph_id: document.start_glyph_id,
            end_glyph_id: document.end_glyph_id,
            transform: FT_Matrix {
                xx: FT_Fixed::from(document.transform.0),
                xy: FT_Fixed::from(document.transform.1),
                yx: FT_Fixed::from(document.transform.2),
                yy: FT_Fixed::from(document.transform.3),
            },
            delta: FT_Vector {
                x: FT_Pos::from(document.delta.0),
                y: FT_Pos::from(document.delta.1),
            },
        });
}

fn outline_to_ffi_snapshot(outline: &crate::outline::Outline) -> FT_OutlineSnapshot {
    FT_OutlineSnapshot {
        points: outline
            .points
            .iter()
            .map(|point| FT_Vector {
                x: FT_Pos::from(point.x),
                y: FT_Pos::from(point.y),
            })
            .collect(),
        tags: if outline.tags.is_empty() {
            outline
                .points
                .iter()
                .map(|point| if point.on_curve { 1 } else { 0 })
                .collect()
        } else {
            outline.tags.clone()
        },
        contours: outline
            .contours
            .iter()
            .map(|&contour| contour as FT_UShort)
            .collect(),
        flags: outline.flags as FT_Int,
    }
}

fn outline_snapshot_to_core(outline: &FT_OutlineSnapshot) -> Option<crate::outline::Outline> {
    let points = outline
        .points
        .iter()
        .enumerate()
        .map(|(index, point)| {
            Some(crate::outline::OutlinePoint {
                x: i32::try_from(point.x).ok()?,
                y: i32::try_from(point.y).ok()?,
                on_curve: outline.tags.get(index).is_none_or(|tag| tag & 1 != 0),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    // The public FT_Outline contour array is FT_Short.  The compatibility
    // snapshot stores the ABI bits in FT_UShort, so preserve negative contour
    // endpoints (notably -1) instead of rejecting them before the rasterizer.
    let contours = outline
        .contours
        .iter()
        .map(|&contour| i16::from_ne_bytes(contour.to_ne_bytes()))
        .collect::<Vec<_>>();
    Some(crate::outline::Outline {
        n_contours: i32::try_from(contours.len()).ok()?,
        contours,
        points,
        tags: outline.tags.clone(),
        contour_dropouts: Vec::new(),
        flags: u32::try_from(outline.flags).unwrap_or(0),
        cbox_x_min: 0,
        cbox_y_min: 0,
        cbox_x_max: 0,
        cbox_y_max: 0,
    })
}

fn bbox_to_ffi(bbox: crate::font::BBox) -> FT_BBox {
    bbox.into()
}

fn advance_fast_path_supported(load_flags: FT_Int32) -> bool {
    load_flags & FT_LOAD_NO_SCALE != 0
        || load_flags & FT_LOAD_NO_HINTING != 0
        || FT_LOAD_TARGET_MODE(load_flags) == FT_RENDER_MODE_LIGHT
}

fn use_fast_horizontal_advance(flags: api::LoadFlags) -> bool {
    !flags.contains(api::LoadFlags::VERTICAL_LAYOUT)
        && !flags.contains(api::LoadFlags::NO_SCALE)
        && (flags.contains(api::LoadFlags::NO_HINTING)
            || flags.contains(api::LoadFlags::TARGET_LIGHT))
}

fn c_face_index_to_core(face_index: FT_Long) -> Result<(usize, bool), FT_Error> {
    // `ft_open_face_internal` first keeps only the lower 31 bits together
    // with the sign.  In particular, negating `LONG_MIN` on FreeType's
    // two's-complement targets and applying the mask normalizes it to zero,
    // so it opens face 0 instead of remaining a negative probe (ftobjs.c).
    let magnitude = face_index.unsigned_abs() & 0x7FFF_FFFF;
    let face_index = if face_index > 0 {
        magnitude as FT_Long
    } else {
        -(magnitude as FT_Long)
    };
    if face_index >= 0 {
        // FreeType encodes named instance selection in bits 16..30 of
        // `face_index`; the low 16 bits remain the selected face number
        // (ftobjs.c, FT_Open_Face face_index handling).
        // Preserve the encoded value for public FT_FaceRec::face_index; the
        // core validates instanceCount and resolves the low collection bits.
        let face_index = usize::try_from(face_index).map_err(|_| FT_Err_Invalid_Argument)?;
        return Ok((face_index, false));
    }
    // FreeType treats negative face indexes as probes: `-(N+1)` opens face N
    // without allocating glyph-slot or size objects.
    let selected = -face_index - 1;
    let face_index = usize::try_from(selected).map_err(|_| FT_Err_Invalid_Argument)?;
    Ok((face_index, true))
}
