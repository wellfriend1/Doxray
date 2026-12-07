//! Native raw auxiliary-channel transfer after per-item transforms. AV1
//! decoding retains Y/Cb/Cr even for identity-matrix GBR signalling; the
//! installed loader transfers the raw Y plane, without limited-range scaling.
use crate::{Failure, Result, avif::Frame, codec};

pub(super) fn attach(
    frame: &mut Frame,
    mut alpha: Frame,
    premultiplied: bool,
    max_pixels: u64,
    max_decoded: u64,
) -> Result<()> {
    // The original transfer rejects duplicate destination Alpha storage,
    // including a derived image which already inherited its child's alpha.
    if frame.alpha_depth.is_some() || !frame.planes[3].is_empty() {
        return Err(Failure("INVALID_IMAGE"));
    }
    codec::dimensions(frame.width, frame.height)?;
    codec::dimensions(alpha.width, alpha.height)?;
    if !matches!(alpha.depth, 8 | 10 | 12) {
        return Err(Failure("INVALID_IMAGE"));
    }
    let samples = u64::from(frame.width) * u64::from(frame.height);
    let used = frame.planes.iter().try_fold(0u64, |bytes, plane| {
        bytes
            .checked_add(
                (plane.len() as u64)
                    .checked_mul(2)
                    .ok_or(Failure("IMAGE_TOO_LARGE"))?,
            )
            .ok_or(Failure("IMAGE_TOO_LARGE"))
    })?;
    if samples > max_pixels
        || samples * 4 > max_decoded
        || used
            .checked_add(samples * 2)
            .is_none_or(|bytes| bytes > max_decoded)
    {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let expected = usize::try_from(u64::from(alpha.width) * u64::from(alpha.height))
        .map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
    if alpha.planes[0].len() != expected {
        return Err(Failure("INVALID_IMAGE"));
    }
    let plane = if (frame.width, frame.height) == (alpha.width, alpha.height) {
        std::mem::take(&mut alpha.planes[0])
    } else {
        let count = usize::try_from(samples).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
        let mut scaled = Vec::new();
        scaled
            .try_reserve_exact(count)
            .map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
        for y in 0..frame.height {
            let ay = (u64::from(y) * u64::from(alpha.height) / u64::from(frame.height)) as usize;
            for x in 0..frame.width {
                let ax = (u64::from(x) * u64::from(alpha.width) / u64::from(frame.width)) as usize;
                scaled.push(alpha.planes[0][ay * alpha.width as usize + ax]);
            }
        }
        scaled
    };
    frame.planes[3] = plane;
    frame.alpha_depth = Some(alpha.depth);
    frame.premultiplied_alpha |= premultiplied;
    Ok(())
}
