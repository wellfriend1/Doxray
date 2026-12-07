use std::sync::atomic::AtomicBool;
use wellfriend_glyph_raster::{
    DeviceTransform, PathCommand, PathLimits, rasterize_path, rasterize_path_tile,
};
fn commands() -> [PathCommand; 5] {
    [
        PathCommand::Move([0, 0]),
        PathCommand::Line([8192, 0]),
        PathCommand::Line([8192, 8192]),
        PathCommand::Line([0, 8192]),
        PathCommand::Close,
    ]
}
fn limits() -> PathLimits {
    PathLimits {
        max_pixels: 4096,
        max_vertices: 4096,
        max_cells: 65536,
    }
}
#[test]
fn raster_tile_matches_global_masks() {
    for transform in [
        [8.0, 0.0, 0.0, 8.0, 3.2, 4.7],
        [8.0, 1.6, 0.8, 8.0, -1.25, 4.7],
        [-8.0, 0.0, 0.0, 8.0, 20.0, -2.3],
    ] {
        let full = rasterize_path(
            &commands(),
            DeviceTransform(transform),
            32,
            32,
            limits(),
            &AtomicBool::new(false),
        )
        .unwrap();
        let tile = rasterize_path_tile(
            &commands(),
            DeviceTransform(transform),
            32,
            32,
            limits(),
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut expanded = vec![0u8; 1024];
        for y in 0..tile.mask.height {
            for x in 0..tile.mask.width {
                expanded[(y + tile.top) * 32 + x + tile.left] =
                    tile.mask.samples[y * tile.mask.width + x];
            }
        }
        assert_eq!(expanded, full.samples);
    }
}
#[test]
fn large_page_allocates_only_glyph_tile() {
    let tile = rasterize_path_tile(
        &commands(),
        DeviceTransform([8.0, 0.0, 0.0, 8.0, 1000.0, 1400.0]),
        1224,
        1584,
        limits(),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(
        (tile.left, tile.top, tile.mask.width, tile.mask.height),
        (1000, 1400, 16, 16)
    );
    assert_eq!(tile.mask.samples, vec![255; 256]);
}
#[test]
fn tile_limits_cancellation_and_empty_clipping() {
    assert!(
        rasterize_path_tile(
            &commands(),
            DeviceTransform([100.0, 0.0, 0.0, 100.0, 0.0, 0.0]),
            1224,
            1584,
            limits(),
            &AtomicBool::new(false)
        )
        .is_err()
    );
    assert!(
        rasterize_path_tile(
            &commands(),
            DeviceTransform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
            32,
            32,
            limits(),
            &AtomicBool::new(true)
        )
        .is_err()
    );
    let tile = rasterize_path_tile(
        &commands(),
        DeviceTransform([1.0, 0.0, 0.0, 1.0, -100.0, -100.0]),
        32,
        32,
        limits(),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(tile.mask.samples.is_empty());
}
