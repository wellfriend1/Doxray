//! Isolated test executable; not an installed worker or a production font loader.
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, sync::atomic::AtomicBool};
use wellfriend_glyph_raster::{Failure, FixedTransform, FontFace, Limits};

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    assert_eq!(
        args.len(),
        2,
        "requires original font and captured C-oracle directory"
    );
    let font = fs::read(PathBuf::from(&args[0])).expect("read isolated font");
    let expected = Sha256::digest(&font).into();
    let limits = Limits {
        max_font_bytes: 2 * 1024 * 1024,
        max_outline_points: 32768,
        max_contours: 1024,
        max_subpixels: 4 * 1024 * 1024,
    };
    let mut face =
        FontFace::from_trusted_bytes(&font, expected, limits).expect("trusted font binding");
    let folder = PathBuf::from(&args[1]);
    let mut count = 0;
    let cancelled = AtomicBool::new(false);
    for scale in [8192, 16384] {
        for glyph in [20, 21, 49, 68, 72, 74, 76, 83, 87, 89] {
            let prefix = folder.join(format!("{glyph}-{scale}-{scale}.original-outline.txt"));
            let meta = fs::read_to_string(prefix.with_extension("txt.filtered.meta"))
                .expect("original bitmap metadata");
            let values: Vec<i64> = meta
                .split_whitespace()
                .map(|s| s.parse().unwrap())
                .collect();
            assert_eq!(values.len(), 4);
            let reference = fs::read(prefix.with_extension("txt.filtered.raw"))
                .expect("original filtered pixels");
            let bitmap = face
                .rasterize(
                    glyph,
                    FixedTransform {
                        xx: scale,
                        xy: 0,
                        yx: 0,
                        yy: scale,
                    },
                    &cancelled,
                )
                .expect("native raster");
            assert_eq!((bitmap.width * 3) as i64, values[0]);
            assert_eq!(bitmap.height as i64, values[1]);
            assert_eq!(i64::from(bitmap.left), values[2]);
            assert_eq!(i64::from(bitmap.top), values[3]);
            assert_eq!(
                bitmap.subpixels, reference,
                "actual C-original LCD bitmap {glyph}/{scale}"
            );
            count += 1;
        }
    }
    assert_eq!(count, 20, "finite oracle count");
    let transform = FixedTransform {
        xx: 16384,
        xy: 0,
        yx: 0,
        yy: 16384,
    };
    let mut tiny = FontFace::from_trusted_bytes(
        &font,
        expected,
        Limits {
            max_subpixels: 1,
            ..limits
        },
    )
    .unwrap();
    assert!(matches!(
        tiny.rasterize(49, transform, &cancelled),
        Err(Failure::RasterLimit)
    ));
    assert!(matches!(
        face.rasterize(u32::MAX, transform, &cancelled),
        Err(Failure::GlyphInvalid)
    ));
    let cancelled = AtomicBool::new(true);
    assert!(matches!(
        face.rasterize(49, transform, &cancelled),
        Err(Failure::Cancelled)
    ));
    println!(
        "{{\"actualOriginalGlyphComparisons\":{count},\"exact\":true,\"budgetGlyphCancellationGroups\":3,\"productionInstalled\":false}}"
    );
}
