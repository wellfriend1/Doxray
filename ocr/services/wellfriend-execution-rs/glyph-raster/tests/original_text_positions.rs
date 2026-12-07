//! Frozen FPDFText_GetCharOrigin values from PDFium 151.0.7891.0, not a
//! recomputed expected-position helper. Source/original hashes are retained by
//! the mandatory 140-page executable comparison driver.
#![allow(clippy::excessive_precision)] // Retain complete original float32 dumps.
use wellfriend_glyph_raster::{HorizontalTextRun, PositionFailure, text_origin};

fn compare(size: f32, widths: &[f32], expected: &[f32]) {
    let mut run = HorizontalTextRun::new(size, widths.len() as u32).unwrap();
    for (&width, &x) in widths.iter().zip(expected) {
        let position = run.claim_glyph(width, 0.0, 0.0).unwrap();
        let origin = text_origin([1.0, 0.0, 0.0, 1.0, 2.0, 26.0], position, 1.0).unwrap();
        assert_eq!(origin[0].to_bits(), x.to_bits());
        assert_eq!(origin[1], 26.0);
    }
}

#[test]
fn original_courier_pixel_boundary() {
    compare(
        8.0,
        &[600.0; 15],
        &[
            2.0,
            6.800_000_190_734_863,
            11.600_000_381_469_727,
            16.400_001_525_878_906,
            21.200_000_762_939_453,
            26.0,
            30.799_999_237_060_547,
            35.599_998_474_121_094,
            40.399_997_711_181_64,
            45.199_996_948_242_19,
            49.999_996_185_302_734,
            54.799_995_422_363_28,
            59.599_994_659_423_83,
            64.399_993_896_484_38,
            69.199_996_948_242_19,
        ],
    );
}

#[test]
fn original_times_width_multiplication_order() {
    compare(
        12.0,
        &[722.0, 500.0, 278.0, 278.0, 444.0, 444.0],
        &[
            2.0,
            10.663_999_557_495_117,
            16.663_999_557_495_117,
            20.0,
            23.336_000_442_504_883,
            28.664_001_464_843_75,
        ],
    );
    compare(
        40.0,
        &[722.0, 444.0, 278.0, 278.0, 500.0, 444.0],
        &[
            2.0,
            30.879_999_160_766_6,
            48.639_999_389_648_44,
            59.759_998_321_533_2,
            70.879_997_253_417_97,
            90.879_997_253_417_97,
        ],
    );
}

#[test]
fn claim_bounds_and_invalid_advance_preserve_position() {
    assert!(HorizontalTextRun::new(f32::NAN, 1).is_err());
    assert!(HorizontalTextRun::new(12.0, 65537).is_err());
    let mut run = HorizontalTextRun::new(10.0, 1).unwrap();
    assert_eq!(
        run.claim_glyph(f32::INFINITY, 0.0, 0.0),
        Err(PositionFailure::AdvanceInvalid)
    );
    assert_eq!(run.end_position(), 0.0);
    assert_eq!(run.claim_glyph(600.0, 2.0, -1.0), Ok(0.0));
    assert_eq!(run.end_position(), 7.0);
    assert_eq!(
        run.claim_glyph(600.0, 0.0, 0.0),
        Err(PositionFailure::GlyphLimit)
    );
    assert!(text_origin([f32::NAN; 6], 0.0, 1.0).is_err());
    assert_eq!(
        text_origin([-1.0, 0.2, 0.0, 1.0, 72.0, 26.0], 7.0, 1.0),
        Ok([65.0, 27.4])
    );
}
