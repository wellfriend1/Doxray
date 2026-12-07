//! Original profile data and input compatibility/intent selection. The profile
//! bytes are data, not a linked libvips/LittleCMS transformation engine.
use crate::{Failure, Result};
use moxcms::{ColorProfile, DataColorSpace, RenderingIntent, TransformOptions};

#[derive(Clone, Copy)]
pub(super) enum SourceSpace {
    Rgb,
    Grey,
    Cmyk,
}
impl SourceSpace {
    fn compatible(self, profile: &ColorProfile) -> bool {
        matches!(
            (self, profile.color_space),
            (Self::Rgb, DataColorSpace::Rgb)
                | (Self::Grey, DataColorSpace::Gray)
                | (Self::Cmyk, DataColorSpace::Cmyk)
        )
    }
    fn fallback(self) -> &'static [u8] {
        match self {
            Self::Rgb => include_bytes!("../data/original-srgb.icc"),
            Self::Grey => include_bytes!("../data/original-sgrey.icc"),
            Self::Cmyk => include_bytes!("../data/original-cmyk.icc"),
        }
    }
}
fn supports(profile: &ColorProfile, intent: RenderingIntent) -> bool {
    if profile.is_matrix_shaper()
        || (profile.color_space == DataColorSpace::Gray && profile.gray_trc.is_some())
    {
        return true;
    }
    match intent {
        RenderingIntent::Perceptual => profile.lut_a_to_b_perceptual.is_some(),
        RenderingIntent::RelativeColorimetric | RenderingIntent::AbsoluteColorimetric => {
            profile.lut_a_to_b_colorimetric.is_some()
        }
        RenderingIntent::Saturation => profile.lut_a_to_b_saturation.is_some(),
    }
}
fn compatible_profile(bytes: &[u8], space: SourceSpace) -> Option<(ColorProfile, RenderingIntent)> {
    let profile = ColorProfile::new_from_slice(bytes).ok()?;
    if !space.compatible(&profile) {
        return None;
    }
    let intent = if supports(&profile, RenderingIntent::Perceptual) {
        RenderingIntent::Perceptual
    } else {
        // The original loader falls back to the header intent only when the
        // requested intent is unavailable, and rejects an invalid header then.
        let header = u32::from_be_bytes(bytes.get(64..68)?.try_into().ok()?);
        if header > 3 {
            return None;
        }
        let intent = RenderingIntent::try_from(header).ok()?;
        if !supports(&profile, intent) {
            return None;
        }
        intent
    };
    Some((profile, intent))
}
pub(super) fn input(
    embedded: Option<&[u8]>,
    space: SourceSpace,
) -> Result<(ColorProfile, RenderingIntent)> {
    embedded
        .and_then(|bytes| compatible_profile(bytes, space))
        .or_else(|| compatible_profile(space.fallback(), space))
        .ok_or(Failure("NATIVE_COLOR_PROFILE_PENDING"))
}
pub(super) fn destination(wide: bool) -> Result<ColorProfile> {
    ColorProfile::new_from_slice(if wide {
        include_bytes!("../data/original-p3.icc")
    } else {
        include_bytes!("../data/original-srgb.icc")
    })
    .map_err(|_| Failure("NATIVE_COLOR_PROFILE_PENDING"))
}
pub(super) fn options(intent: RenderingIntent) -> TransformOptions {
    TransformOptions {
        rendering_intent: intent,
        // Preserve ICC TRC authority instead of preferring optional CICP data.
        allow_use_cicp_transfer: false,
        interpolation_method: moxcms::InterpolationMethod::Tetrahedral,
        barycentric_weight_scale: moxcms::BarycentricWeightScale::High,
        ..TransformOptions::default()
    }
}
