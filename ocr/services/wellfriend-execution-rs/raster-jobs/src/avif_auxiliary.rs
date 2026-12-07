//! Native associated-item readers. Auxiliary alpha must be selected by the
//! actual auxl relationship and alpha auxC property, never item position.
use crate::{
    Failure, Result,
    avif::{be32, boxes},
    avif_transforms::CleanAperture,
};
use std::collections::BTreeMap;

pub(super) type Property<'a> = ([u8; 4], &'a [u8]);
pub(super) type ItemProperties<'a> = BTreeMap<u32, Vec<Property<'a>>>;

pub(super) fn is_alpha_property(value: &[u8]) -> Result<bool> {
    if value.len() < 5 || value[0] != 0 {
        return Err(Failure("INVALID_IMAGE"));
    }
    let urn = &value[4..];
    let end = urn
        .iter()
        .position(|byte| *byte == 0)
        .ok_or(Failure("INVALID_IMAGE"))?;
    Ok(matches!(
        &urn[..end],
        b"urn:mpeg:avc:2015:auxid:1"
            | b"urn:mpeg:hevc:2015:auxid:1"
            | b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha"
    ))
}

// The original per-item decode applies declared NCLX after geometry and
// auxiliary-channel transfer. A grid/identity child keeps its own signalling.
pub(super) fn color_properties(
    frame: &mut crate::avif::Frame,
    properties: &[Property<'_>],
) -> Result<()> {
    for &(kind, value) in properties {
        if kind != *b"colr" {
            continue;
        }
        let marker = value.get(..4).ok_or(Failure("INVALID_IMAGE"))?;
        if marker != b"nclx" && marker != b"nclc" {
            continue;
        }
        if value.len() != if marker == b"nclx" { 11 } else { 10 } {
            return Err(Failure("INVALID_IMAGE"));
        }
        let read = |index: usize| u32::from(u16::from_be_bytes([value[index], value[index + 1]]));
        frame.primaries = read(4);
        frame.transfer = read(6);
        frame.matrix = read(8);
        frame.full = if marker == b"nclx" {
            value[10] & 0x80 != 0
        } else {
            frame.matrix == 0
        };
    }
    Ok(())
}

pub(super) fn associated<'a>(
    nested: &[Property<'a>],
    catalogue: &[Property<'a>],
) -> Result<ItemProperties<'a>> {
    let mut result: ItemProperties<'a> = BTreeMap::new();
    let mut total = 0usize;
    for (_, ipma) in nested.iter().filter(|(kind, _)| kind == b"ipma") {
        if ipma.len() < 8 || ipma[0] > 1 {
            return Err(Failure("INVALID_IMAGE"));
        }
        let entries = be32(&ipma[4..])?;
        if entries > 4096 {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        let mut cursor = 8;
        for _ in 0..entries {
            let id = if ipma[0] == 0 {
                let data = ipma
                    .get(cursor..cursor + 2)
                    .ok_or(Failure("INVALID_IMAGE"))?;
                cursor += 2;
                u32::from(u16::from_be_bytes(data.try_into().unwrap()))
            } else {
                let id = be32(ipma.get(cursor..).ok_or(Failure("INVALID_IMAGE"))?)?;
                cursor += 4;
                id
            };
            let count = *ipma.get(cursor).ok_or(Failure("INVALID_IMAGE"))?;
            cursor += 1;
            for _ in 0..count {
                total += 1;
                if total > 65536 {
                    return Err(Failure("IMAGE_TOO_LARGE"));
                }
                let index = if ipma[3] & 1 != 0 {
                    let data = ipma
                        .get(cursor..cursor + 2)
                        .ok_or(Failure("INVALID_IMAGE"))?;
                    cursor += 2;
                    usize::from(u16::from_be_bytes(data.try_into().unwrap()) & 0x7fff)
                } else {
                    let index =
                        usize::from(*ipma.get(cursor).ok_or(Failure("INVALID_IMAGE"))? & 0x7f);
                    cursor += 1;
                    index
                };
                if index != 0 {
                    let property = *catalogue.get(index - 1).ok_or(Failure("INVALID_IMAGE"))?;
                    result.entry(id).or_default().push(property);
                }
            }
        }
        if cursor != ipma.len() {
            return Err(Failure("INVALID_IMAGE"));
        }
    }
    Ok(result)
}

pub(super) fn transforms<'a>(properties: &[Property<'a>]) -> Result<Vec<Property<'a>>> {
    let mut result = Vec::new();
    for &(kind, value) in properties {
        match &kind {
            b"irot" | b"imir" => {
                if value.len() != 1 {
                    return Err(Failure("INVALID_IMAGE"));
                }
                result.push((kind, value));
            }
            b"clap" => {
                CleanAperture::parse(value)?;
                result.push((kind, value));
            }
            b"iscl" => return Err(Failure("NATIVE_AVIF_TRANSFORM_PENDING")),
            b"pasp" if value.len() != 8 || be32(value)? != be32(&value[4..])? => {
                return Err(Failure("NATIVE_AVIF_TRANSFORM_PENDING"));
            }
            _ => {}
        }
        if result.len() > 4096 {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
    }
    Ok(result)
}
