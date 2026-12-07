//! AVIF container and AV1 decode entirely in Rust. The dav1d-shaped symbols
//! below are rav1d's Rust functions, with assembly and C engines disabled.
use crate::{Failure, Result, codec};
use image::RgbaImage;
use rav1d::include::dav1d::{
    data::Dav1dData,
    dav1d::{Dav1dContext, Dav1dSettings},
    picture::Dav1dPicture,
};
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_get_picture,
    dav1d_open, dav1d_picture_unref, dav1d_send_data,
};
use std::{mem::MaybeUninit, ptr::NonNull};

struct Decoder {
    context: Option<Dav1dContext>,
}
impl Decoder {
    fn new(max_pixels: u64) -> Result<Self> {
        let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
        // SAFETY: the native Rust API initializes the complete settings value
        // at a correctly aligned, exclusive stack address.
        unsafe {
            dav1d_default_settings(NonNull::new(settings.as_mut_ptr()).unwrap());
        }
        // SAFETY: default_settings initialized all fields, including callbacks.
        let mut settings = unsafe { settings.assume_init() };
        settings.n_threads = 1;
        settings.max_frame_delay = 1;
        settings.frame_size_limit =
            u32::try_from(max_pixels).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
        settings.apply_grain = 1;
        settings.strict_std_compliance = 1;
        let mut context = None;
        // SAFETY: both pointers are valid exclusive stack values for this call.
        let result = unsafe {
            dav1d_open(
                Some(NonNull::from(&mut context)),
                Some(NonNull::from(&mut settings)),
            )
        };
        if result.0 < 0 || context.is_none() {
            return Err(Failure("INVALID_IMAGE"));
        }
        Ok(Self { context })
    }
    fn frame(&mut self) -> Result<Option<Picture>> {
        let mut picture = Picture(Dav1dPicture::default());
        // SAFETY: this context is live until Drop and picture is exclusive.
        let result =
            unsafe { dav1d_get_picture(self.context, Some(NonNull::from(&mut picture.0))) };
        if result.0 == -libc::EAGAIN {
            return Ok(None);
        }
        if result.0 < 0 {
            return Err(Failure("INVALID_IMAGE"));
        }
        Ok(Some(picture))
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: this is the sole owner of the opened context. close clears it.
        unsafe {
            dav1d_close(Some(NonNull::from(&mut self.context)));
        }
    }
}
struct Packet(Dav1dData);
impl Packet {
    fn new(bytes: &[u8]) -> Result<Self> {
        let mut packet = Self(Dav1dData::default());
        // SAFETY: data_create writes an initialized allocation-owning packet and
        // returns storage of exactly bytes.len(). No other owner accesses it.
        let destination =
            unsafe { dav1d_data_create(Some(NonNull::from(&mut packet.0)), bytes.len()) };
        if destination.is_null() {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        // SAFETY: distinct initialized source and native allocation have equal
        // validated lengths and do not overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), destination, bytes.len());
        }
        Ok(packet)
    }
}
impl Drop for Packet {
    fn drop(&mut self) {
        // SAFETY: the packet has one owner. send_data clears transferred storage;
        // unref handles either the remaining storage or an empty packet exactly once.
        unsafe {
            dav1d_data_unref(Some(NonNull::from(&mut self.0)));
        }
    }
}
struct Picture(Dav1dPicture);
impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: this initialized picture owns its decoder references exclusively.
        unsafe {
            dav1d_picture_unref(Some(NonNull::from(&mut self.0)));
        }
    }
}
pub struct Frame {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) depth: u8,
    pub(super) layout: u32,
    pub(super) matrix: u32,
    pub(super) full: bool,
    pub(super) primaries: u32,
    pub(super) transfer: u32,
    pub(super) alpha_depth: Option<u8>,
    pub(super) premultiplied_alpha: bool,
    pub(super) planes: [Vec<u16>; 4],
}
impl Picture {
    fn copy(&self, max_pixels: u64, max_decoded: u64) -> Result<Frame> {
        let width = u32::try_from(self.0.p.w).map_err(|_| Failure("INVALID_IMAGE"))?;
        let height = u32::try_from(self.0.p.h).map_err(|_| Failure("INVALID_IMAGE"))?;
        codec::dimensions(width, height)?;
        if u64::from(width) * u64::from(height) > max_pixels
            || u64::from(width) * u64::from(height) * 4 > max_decoded
        {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        let depth = u8::try_from(self.0.p.bpc).map_err(|_| Failure("INVALID_IMAGE"))?;
        if !matches!(depth, 8 | 10 | 12) || self.0.p.layout > 3 {
            return Err(Failure("INVALID_IMAGE"));
        }
        let header = self.0.seq_hdr.ok_or(Failure("INVALID_IMAGE"))?;
        // SAFETY: the picture's retained sequence reference keeps the header
        // initialized and live through this borrowed, read-only copy.
        let header = unsafe { header.as_ref() };
        let mut frame = Frame {
            width,
            height,
            depth,
            layout: self.0.p.layout,
            matrix: header.mtrx,
            full: header.color_range != 0,
            primaries: header.pri,
            transfer: header.trc,
            alpha_depth: None,
            premultiplied_alpha: false,
            planes: std::array::from_fn(|_| Vec::new()),
        };
        let (sx, sy) = match frame.layout {
            0 | 3 => (0, 0),
            1 => (1, 1),
            2 => (1, 0),
            _ => return Err(Failure("INVALID_IMAGE")),
        };
        let mut allocated = 0usize;
        for plane in 0..if frame.layout == 0 { 1 } else { 3 } {
            let (w, h) = if plane == 0 {
                (width, height)
            } else {
                (width.div_ceil(1 << sx), height.div_ceil(1 << sy))
            };
            let samples = (w as usize)
                .checked_mul(h as usize)
                .ok_or(Failure("IMAGE_TOO_LARGE"))?;
            allocated = allocated
                .checked_add(samples.checked_mul(2).ok_or(Failure("IMAGE_TOO_LARGE"))?)
                .ok_or(Failure("IMAGE_TOO_LARGE"))?;
            if allocated as u64 > max_decoded {
                return Err(Failure("IMAGE_TOO_LARGE"));
            }
            let bytes_per_sample = if depth == 8 { 1usize } else { 2 };
            let row_bytes = (w as usize)
                .checked_mul(bytes_per_sample)
                .ok_or(Failure("IMAGE_TOO_LARGE"))?;
            let stride = self.0.stride[usize::from(plane != 0)];
            if stride <= 0 || (stride as usize) < row_bytes || (stride as usize) > 512 << 20 {
                return Err(Failure("INVALID_IMAGE"));
            }
            let data = self.0.data[plane].ok_or(Failure("INVALID_IMAGE"))?;
            frame.planes[plane]
                .try_reserve_exact(samples)
                .map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
            for row in 0..h as usize {
                let offset = row
                    .checked_mul(stride as usize)
                    .filter(|n| *n <= isize::MAX as usize)
                    .ok_or(Failure("IMAGE_TOO_LARGE"))?;
                // SAFETY: the live native picture allocation contains h rows
                // of its plane with this positive validated native stride.
                // row_bytes is no greater than stride; no write or alias occurs.
                let bytes = unsafe {
                    std::slice::from_raw_parts(data.as_ptr().cast::<u8>().add(offset), row_bytes)
                };
                if depth == 8 {
                    frame.planes[plane].extend(bytes.iter().map(|v| u16::from(*v)));
                } else {
                    frame.planes[plane].extend(
                        bytes
                            .chunks_exact(2)
                            .map(|v| u16::from_ne_bytes([v[0], v[1]])),
                    );
                }
            }
        }
        Ok(frame)
    }
}
pub(super) fn decode_frame(bytes: &[u8], max_pixels: u64, max_decoded: u64) -> Result<Frame> {
    if bytes.is_empty() || bytes.len() as u64 > crate::MAX_INPUT {
        return Err(Failure("INVALID_IMAGE"));
    }
    let mut decoder = Decoder::new(max_pixels)?;
    let mut packet = Packet::new(bytes)?;
    let mut result = None;
    let mut calls = 0;
    loop {
        calls += 1;
        if calls > 1024 {
            return Err(Failure("INVALID_IMAGE"));
        }
        let previous = packet.0.sz;
        if previous > 0 {
            // SAFETY: the opened context and exclusive allocation-owning
            // packet are live. The Rust function updates transferred ownership.
            let sent =
                unsafe { dav1d_send_data(decoder.context, Some(NonNull::from(&mut packet.0))) };
            if sent.0 < 0 && sent.0 != -libc::EAGAIN {
                return Err(Failure("INVALID_IMAGE"));
            }
        }
        let mut frames = 0;
        while let Some(picture) = decoder.frame()? {
            if result.is_some() {
                return Err(Failure("ANIMATED_IMAGE_UNSUPPORTED"));
            }
            result = Some(picture.copy(max_pixels, max_decoded)?);
            frames += 1;
        }
        if packet.0.sz == 0 {
            break;
        }
        if previous == packet.0.sz && frames == 0 {
            return Err(Failure("INVALID_IMAGE"));
        }
    }
    result.ok_or(Failure("INVALID_IMAGE"))
}
struct Container<'a> {
    primary: u32,
    properties: crate::avif_auxiliary::ItemProperties<'a>,
    icc: Option<&'a [u8]>,
}
pub(super) fn be32(bytes: &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(
        bytes
            .get(..4)
            .ok_or(Failure("INVALID_IMAGE"))?
            .try_into()
            .unwrap(),
    ))
}
pub(super) fn boxes(bytes: &[u8]) -> Result<Vec<([u8; 4], &[u8])>> {
    let mut cursor = 0usize;
    let mut result = Vec::new();
    while cursor < bytes.len() {
        if result.len() >= 4096 || bytes.len() - cursor < 8 {
            return Err(Failure("INVALID_IMAGE"));
        }
        let mut size = u64::from(be32(&bytes[cursor..])?);
        let kind = bytes[cursor + 4..cursor + 8].try_into().unwrap();
        let mut header = 8usize;
        if size == 1 {
            size = u64::from_be_bytes(
                bytes
                    .get(cursor + 8..cursor + 16)
                    .ok_or(Failure("INVALID_IMAGE"))?
                    .try_into()
                    .unwrap(),
            );
            header = 16;
        } else if size == 0 {
            size = (bytes.len() - cursor) as u64;
        }
        let size = usize::try_from(size).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
        let end = cursor
            .checked_add(size)
            .filter(|n| *n <= bytes.len())
            .ok_or(Failure("INVALID_IMAGE"))?;
        if size < header {
            return Err(Failure("INVALID_IMAGE"));
        }
        result.push((kind, &bytes[cursor + header..end]));
        cursor = end;
    }
    Ok(result)
}
fn container(bytes: &[u8]) -> Result<Container<'_>> {
    let top = boxes(bytes)?;
    let meta = top
        .iter()
        .find(|(kind, _)| kind == b"meta")
        .map(|(_, bytes)| *bytes)
        .ok_or(Failure("INVALID_IMAGE"))?;
    let children = boxes(meta.get(4..).ok_or(Failure("INVALID_IMAGE"))?)?;
    let pitm = children
        .iter()
        .find(|(kind, _)| kind == b"pitm")
        .map(|(_, bytes)| *bytes)
        .ok_or(Failure("INVALID_IMAGE"))?;
    let primary = if pitm.first() == Some(&0) {
        u32::from(u16::from_be_bytes(
            pitm.get(4..6)
                .ok_or(Failure("INVALID_IMAGE"))?
                .try_into()
                .unwrap(),
        ))
    } else {
        be32(pitm.get(4..).ok_or(Failure("INVALID_IMAGE"))?)?
    };
    let mut result = Container {
        primary,
        properties: Default::default(),
        icc: None,
    };
    let Some(iprp) = children
        .iter()
        .find(|(kind, _)| kind == b"iprp")
        .map(|(_, bytes)| *bytes)
    else {
        return Ok(result);
    };
    let nested = boxes(iprp)?;
    let Some(ipco) = nested
        .iter()
        .find(|(kind, _)| kind == b"ipco")
        .map(|(_, bytes)| *bytes)
    else {
        return Ok(result);
    };
    let catalogue = boxes(ipco)?;
    let properties = crate::avif_auxiliary::associated(&nested, &catalogue)?;
    let primary_properties = properties.get(&primary).map(Vec::as_slice).unwrap_or(&[]);
    for &(kind, value) in primary_properties {
        if kind != *b"colr" {
            continue;
        }
        match value.get(..4) {
            Some(marker) if marker == b"prof" || marker == b"rICC" => {
                let profile = &value[4..];
                if profile.len() > 16 << 20 {
                    return Err(Failure("IMAGE_TOO_LARGE"));
                }
                result.icc = Some(profile);
            }
            _ => {}
        }
    }
    result.properties = properties;
    Ok(result)
}

impl Frame {
    pub(super) fn has_plane(&self, plane: usize) -> bool {
        match plane {
            0 => true,
            1 | 2 => self.layout != 0,
            3 => self.alpha_depth.is_some(),
            _ => false,
        }
    }
    pub(super) fn sample(&self, plane: usize, x: u32, y: u32) -> u16 {
        let (sx, sy) = match self.layout {
            1 => (1, 1),
            2 => (1, 0),
            _ => (0, 0),
        };
        let (w, x, y) = if plane == 0 || plane == 3 {
            (self.width, x, y)
        } else {
            (self.width.div_ceil(1 << sx), x >> sx, y >> sy)
        };
        self.planes[plane][y as usize * w as usize + x as usize]
    }
}

pub fn decode_bounded(
    bytes: &[u8],
    max_pixels: u64,
    max_decoded: u64,
    max_metadata: u64,
) -> Result<codec::Decoded> {
    let container = container(bytes)?;
    if container
        .icc
        .is_some_and(|value| value.len() as u64 > max_metadata)
    {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let items = crate::avif_items::Items::parse(bytes)?;
    if items.primary != container.primary {
        return Err(Failure("INVALID_IMAGE"));
    }
    items.decode_graph(&container.properties)?;
    let mut decoded_items = 0usize;
    let mut color = crate::avif_grid::decode(
        &items,
        &container.properties,
        items.primary,
        max_pixels,
        max_decoded,
        &mut decoded_items,
    )?;
    let (width, height) = (color.width, color.height);
    // Final decoding uses the installed loader's permissive chroma-default
    // route; strict bilinear conversion remains inside odd-plane transforms.
    let route = crate::avif_color_route::plan(&color)?;
    if route.upsample {
        color = crate::avif_planes::to_444(color, max_pixels, max_decoded)?;
    }
    let converter = crate::avif_color::Converter::new(&color, route)?;
    let (pixels, wide_pixels) = if color.depth > 8 {
        if u64::from(width) * u64::from(height) * 12 > max_decoded {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        let mut wide = crate::raster_samples::WidePixels::from_fn(width, height, |x, y| {
            let mut samples = converter
                .samples(&color, x, y)
                .map(|sample| sample << (16 - color.depth));
            if color.alpha_depth.is_none() {
                samples[3] = 65535;
            }
            image::Rgba(samples)
        });
        crate::raster_samples::profile16(&mut wide, container.icc, false)?;
        (crate::raster_samples::narrow(&wide), Some(wide))
    } else {
        let mut pixels = RgbaImage::from_fn(width, height, |x, y| converter.pixel(&color, x, y));
        crate::raster_samples::profile8(&mut pixels, container.icc, false)?;
        (pixels, None)
    };
    Ok(codec::Decoded {
        pixels,
        wide_pixels,
        format: "avif",
        width,
        height,
        has_alpha: color.alpha_depth.is_some(),
        orientation: 1,
    })
}
