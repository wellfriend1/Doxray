//! Original float32 positions within a horizontal text object. Font mapping,
//! text-object boundaries and device transforms remain caller responsibilities.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PositionFailure {
    FontSize,
    GlyphLimit,
    AdvanceInvalid,
    OriginInvalid,
}

pub struct HorizontalTextRun {
    font_size: f32,
    position: f32,
    glyphs: u32,
    limit: u32,
}

impl HorizontalTextRun {
    pub fn new(font_size: f32, max_glyphs: u32) -> Result<Self, PositionFailure> {
        if !font_size.is_finite() || font_size <= 0.0 || font_size > 1000.0 {
            return Err(PositionFailure::FontSize);
        }
        if max_glyphs == 0 || max_glyphs > 65536 {
            return Err(PositionFailure::GlyphLimit);
        }
        Ok(Self {
            font_size,
            position: 0.0,
            glyphs: 0,
            limit: max_glyphs,
        })
    }

    /// Claim a glyph before drawing, returning its original relative position.
    /// Width is in 1/1000 em units; spaces are in unscaled text coordinates.
    /// The separate float32 operations match CPDF_TextObject::CalcPositionData.
    pub fn claim_glyph(
        &mut self,
        width: f32,
        word_space: f32,
        char_space: f32,
    ) -> Result<f32, PositionFailure> {
        if self.glyphs >= self.limit {
            return Err(PositionFailure::GlyphLimit);
        }
        if [width, word_space, char_space]
            .iter()
            .any(|v| !v.is_finite() || v.abs() > 65536.0)
        {
            return Err(PositionFailure::AdvanceInvalid);
        }
        let origin = self.position;
        let mut next = origin;
        next += width * self.font_size / 1000.0;
        next += word_space;
        next += char_space;
        if !next.is_finite() || next.abs() > 1_000_000_000.0 {
            return Err(PositionFailure::AdvanceInvalid);
        }
        self.position = next;
        self.glyphs += 1;
        Ok(origin)
    }

    pub fn end_position(&self) -> f32 {
        self.position
    }
}

/// Transform the run-relative position once, retaining float32 multiply/add
/// order. Do not advance an already translated matrix once per glyph.
pub fn text_origin(
    matrix: [f32; 6],
    position: f32,
    horizontal_scaling: f32,
) -> Result<[f32; 2], PositionFailure> {
    if matrix
        .iter()
        .any(|v| !v.is_finite() || v.abs() > 100_000_000.0)
        || !position.is_finite()
        || position.abs() > 1_000_000_000.0
        || !horizontal_scaling.is_finite()
        || horizontal_scaling.abs() > 1024.0
    {
        return Err(PositionFailure::OriginInvalid);
    }
    let delta = position * horizontal_scaling;
    let origin = [matrix[0] * delta + matrix[4], matrix[1] * delta + matrix[5]];
    if origin
        .iter()
        .any(|v| !v.is_finite() || v.abs() > 1_000_000_000.0)
    {
        return Err(PositionFailure::OriginInvalid);
    }
    Ok(origin)
}
