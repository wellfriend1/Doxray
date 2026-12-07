//! Native AV1 grid/identity composition. Decode one ordered tile at a time;
//! first-tile sample layout is conserved and edges use actual plane extents.
use crate::{
    Failure, Result,
    avif::{Frame, decode_frame},
    avif_auxiliary::{ItemProperties, color_properties, transforms},
    avif_items::Items,
    codec,
};
use std::collections::BTreeSet;

pub(super) fn geometry(frame: &Frame, plane: usize) -> (u32, u32) {
    if plane == 0 || plane == 3 {
        (1, 1)
    } else {
        match frame.layout {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        }
    }
}
pub(super) fn canvas(
    template: &Frame,
    width: u32,
    height: u32,
    max_pixels: u64,
    max_decoded: u64,
) -> Result<Frame> {
    codec::dimensions(width, height)?;
    let pixels = u64::from(width) * u64::from(height);
    if pixels > max_pixels || pixels * 4 > max_decoded {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let mut result = Frame {
        width,
        height,
        depth: template.depth,
        layout: template.layout,
        matrix: template.matrix,
        full: template.full,
        primaries: template.primaries,
        transfer: template.transfer,
        alpha_depth: template.alpha_depth,
        premultiplied_alpha: template.premultiplied_alpha,
        planes: std::array::from_fn(|_| Vec::new()),
    };
    let mut bytes = 0u64;
    for plane in 0..4 {
        if !template.has_plane(plane) {
            continue;
        }
        let (sx, sy) = geometry(template, plane);
        let samples = u64::from(width.div_ceil(sx)) * u64::from(height.div_ceil(sy));
        bytes = bytes
            .checked_add(samples * 2)
            .filter(|n| *n <= max_decoded)
            .ok_or(Failure("IMAGE_TOO_LARGE"))?;
        let count = usize::try_from(samples).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
        result.planes[plane]
            .try_reserve_exact(count)
            .map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
        result.planes[plane].resize(count, 0);
    }
    Ok(result)
}
fn transformed(
    frame: Frame,
    properties: &ItemProperties<'_>,
    id: u32,
    max_pixels: u64,
    max_decoded: u64,
) -> Result<Frame> {
    let selected = properties.get(&id).map(Vec::as_slice).unwrap_or(&[]);
    let operations = transforms(selected)?;
    if operations.is_empty() {
        return Ok(frame);
    }
    crate::avif_planes::apply(frame, &operations, max_pixels, max_decoded)
}

fn paste(output: &mut Frame, tile: &Frame, x: u32, y: u32) -> Result<()> {
    if x >= output.width
        || y >= output.height
        || tile.layout != output.layout
        || tile.depth != output.depth
    {
        return Err(Failure("INVALID_IMAGE"));
    }
    for plane in 0..4 {
        // The original clones the first tile's channels. A later tile's
        // absent alpha leaves the opaque canvas; an extra alpha is skipped.
        if !output.has_plane(plane) || !tile.has_plane(plane) {
            continue;
        }
        if plane == 3 && output.alpha_depth != tile.alpha_depth {
            return Err(Failure("INVALID_IMAGE"));
        }
        let (sx, sy) = geometry(output, plane);
        let (ow, oh) = (output.width.div_ceil(sx), output.height.div_ceil(sy));
        let (tw, th) = (tile.width.div_ceil(sx), tile.height.div_ceil(sy));
        // HEIF plane placement uses ceil division of the luma origin.
        let (px, py) = (x.div_ceil(sx), y.div_ceil(sy));
        if px > ow || py > oh {
            return Err(Failure("INVALID_IMAGE"));
        }
        let (w, h) = (tw.min(ow - px), th.min(oh - py));
        for row in 0..h {
            let source = row as usize * tw as usize;
            let destination = (py + row) as usize * ow as usize + px as usize;
            output.planes[plane][destination..destination + w as usize]
                .copy_from_slice(&tile.planes[plane][source..source + w as usize]);
        }
    }
    Ok(())
}
fn signaled_size(properties: &ItemProperties<'_>, id: u32, frame: &Frame) -> Result<()> {
    let mut signaled = None;
    for &(kind, value) in properties.get(&id).map(Vec::as_slice).unwrap_or(&[]) {
        if kind != *b"ispe" {
            continue;
        }
        if value.len() != 12 || signaled.is_some() {
            return Err(Failure("INVALID_IMAGE"));
        }
        signaled = Some((
            u32::from_be_bytes(value[4..8].try_into().unwrap()),
            u32::from_be_bytes(value[8..12].try_into().unwrap()),
        ));
    }
    if signaled.is_some_and(|size| size != (frame.width, frame.height)) {
        return Err(Failure("INVALID_IMAGE"));
    }
    Ok(())
}
pub(super) fn decode(
    items: &Items<'_>,
    properties: &ItemProperties<'_>,
    id: u32,
    max_pixels: u64,
    max_decoded: u64,
    count: &mut usize,
) -> Result<Frame> {
    let mut active = BTreeSet::new();
    item(
        items,
        properties,
        id,
        max_pixels,
        max_decoded,
        count,
        &mut active,
    )
}
fn item(
    items: &Items<'_>,
    properties: &ItemProperties<'_>,
    id: u32,
    max_pixels: u64,
    max_decoded: u64,
    count: &mut usize,
    active: &mut BTreeSet<u32>,
) -> Result<Frame> {
    *count += 1;
    if *count > 4096 || active.len() >= 32 {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    if !active.insert(id) {
        return Err(Failure("INVALID_IMAGE"));
    }
    let result = (|| {
        let kind = items.kind(id)?;
        let frame = match &kind {
            b"av01" => {
                let data = items.data(id)?;
                let metadata = avif_parse::AV1Metadata::parse_av1_bitstream(&data)
                    .map_err(|_| Failure("INVALID_IMAGE"))?;
                codec::dimensions(
                    metadata.max_frame_width.get(),
                    metadata.max_frame_height.get(),
                )?;
                if u64::from(metadata.max_frame_width.get())
                    * u64::from(metadata.max_frame_height.get())
                    > max_pixels
                {
                    return Err(Failure("IMAGE_TOO_LARGE"));
                }
                decode_frame(&data, max_pixels, max_decoded)?
            }
            b"iden" => {
                let targets = items.references(id, *b"dimg");
                if targets.len() != 1 {
                    return Err(Failure("INVALID_IMAGE"));
                }
                item(
                    items,
                    properties,
                    targets[0],
                    max_pixels,
                    max_decoded,
                    count,
                    active,
                )?
            }
            b"grid" => {
                let data = items.data(id)?;
                if data.len() < 8 || data[0] != 0 {
                    return Err(Failure("INVALID_IMAGE"));
                }
                let (rows, columns) = (u32::from(data[2]) + 1, u32::from(data[3]) + 1);
                let (width, height) = if data[1] & 1 == 0 {
                    (
                        u32::from(u16::from_be_bytes(data[4..6].try_into().unwrap())),
                        u32::from(u16::from_be_bytes(data[6..8].try_into().unwrap())),
                    )
                } else {
                    if data.len() < 12 {
                        return Err(Failure("INVALID_IMAGE"));
                    }
                    (
                        u32::from_be_bytes(data[4..8].try_into().unwrap()),
                        u32::from_be_bytes(data[8..12].try_into().unwrap()),
                    )
                };
                codec::dimensions(width, height)?;
                if u64::from(width) * u64::from(height) > max_pixels
                    || u64::from(width) * u64::from(height) * 4 > max_decoded
                {
                    return Err(Failure("IMAGE_TOO_LARGE"));
                }
                let targets = items.references(id, *b"dimg");
                if targets.len() != (rows * columns) as usize || targets.len() > 4096 {
                    return Err(Failure("INVALID_IMAGE"));
                }
                let mut output: Option<Frame> = None;
                let mut tile_size = None;
                for (index, tile_id) in targets.iter().enumerate() {
                    let tile = item(
                        items,
                        properties,
                        *tile_id,
                        max_pixels,
                        max_decoded,
                        count,
                        active,
                    )?;
                    if u64::from(tile.width) * u64::from(columns) < u64::from(width)
                        || u64::from(tile.height) * u64::from(rows) < u64::from(height)
                    {
                        return Err(Failure("INVALID_IMAGE"));
                    }
                    if let Some(size) = tile_size {
                        if size != (tile.width, tile.height) {
                            return Err(Failure("INVALID_IMAGE"));
                        }
                    } else {
                        tile_size = Some((tile.width, tile.height));
                    }
                    if output.is_none() {
                        let mut image = canvas(&tile, width, height, max_pixels, max_decoded)?;
                        if let Some(depth) = image.alpha_depth {
                            image.planes[3].fill(((1u32 << depth) - 1) as u16);
                        }
                        output = Some(image);
                    }
                    let x = (index as u32 % columns) * tile.width;
                    let y = (index as u32 / columns) * tile.height;
                    let image = output.as_mut().unwrap();
                    if image.layout != tile.layout {
                        return Err(Failure("INVALID_IMAGE"));
                    }
                    // The installed original checks chroma here but discards
                    // copy_image_to's returned error. Preserve its partial
                    // channel copy and untouched canvas on depth/origin errors.
                    let _ = paste(image, &tile, x, y);
                }
                output.ok_or(Failure("INVALID_IMAGE"))?
            }
            _ => return Err(Failure("NATIVE_AVIF_DERIVED_ITEM_PENDING")),
        };
        // Identity-derived items inherit their child's decoded dimensions.
        if kind != *b"iden" {
            signaled_size(properties, id, &frame)?;
        }
        let mut frame = transformed(frame, properties, id, max_pixels, max_decoded)?;
        if let Some(alpha_id) = items.alpha_source(id, properties)? {
            // Reuse the same active path and global decode counter for alpha,
            // including nested grids/identity and alpha's own auxiliary items.
            let alpha = item(
                items,
                properties,
                alpha_id,
                max_pixels,
                max_decoded,
                count,
                active,
            )?;
            crate::avif_alpha::attach(
                &mut frame,
                alpha,
                !items.references(id, *b"prem").is_empty(),
                max_pixels,
                max_decoded,
            )?;
        }
        color_properties(
            &mut frame,
            properties.get(&id).map(Vec::as_slice).unwrap_or(&[]),
        )?;
        Ok(frame)
    })();
    active.remove(&id);
    result
}
