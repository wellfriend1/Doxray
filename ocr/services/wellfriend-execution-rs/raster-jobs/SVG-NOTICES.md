# Native font SVG dependencies

The embedded held-font SVG path uses resvg0.47.0 and usvg0.47.0 as Rust libraries, with default features disabled. No CLI, host font search, system font, memory-mapped font, browser or alternate transformation process is selected. JPEG/PNG data images are decoded and bounded with existing native image codecs and normalized to PNG in memory before the SVG renderer receives them.

Resvg/usvg are copyright the Resvg Authors, licensed Apache-2.0 OR MIT. Conserved upstream texts are data/svg-LICENSE-MIT.txt and data/svg-LICENSE-APACHE.txt. Tiny-skia retains its BSD3-Clause license through the published dependency; roxmltree retains MIT OR Apache-2.0; flate2 retains MIT OR Apache-2.0. Each dependency retains its published package copyright/license. No library source or proprietary font is copied or relabeled here.

Leaf lock metadata is authored from actual cached published resvg Cargo.lock and package archives, preserving previous dependency versions/checksums; the cached root resvg package checksum is the SHA256 of its actual published crate archive. Features and physical rendering remain uncompiled/unverified. No Cargo resolver/build/check/test or runtime qualification has occurred during this implementation-first phase.
