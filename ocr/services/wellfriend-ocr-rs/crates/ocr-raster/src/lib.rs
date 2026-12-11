//! Wellfriend OCR raster stage (docs/ocr/rust-engine-plan.md §6.1,
//! architecture §5.2 rule 5).
//!
//! * [`decode`]: byte-sniffed image decoding with the 60-megapixel cap
//!   checked from headers before any pixel is decoded; EXIF orientation;
//!   CMYK, 16-bit, palette and ICC-tagged images to 8-bit sRGB; alpha
//!   flattened on white. Single-frame JPEG, PNG, WebP, TIFF and AVIF use the
//!   execution workspace's proven canonical decoder (`wellfriend-raster-jobs`);
//!   GIF, BMP, animated images (first frame) and multi-page TIFF use `image`
//!   and `tiff` directly.
//! * [`pdf`]: PDF pages rendered with hayro (password-protected files are
//!   decrypted in memory with lopdf first), page text with word boxes from
//!   the text layer, and a text-only render for born-digital triage.
//! * [`prepare`]: greyscale, Lanczos3 downscaling (never upscaling), JPEG
//!   (quality 85) and PNG encoding, and overlapping tiles for tall pages.

pub mod decode;
#[cfg(any(test, feature = "fixtures"))]
pub mod fixtures;
pub mod fonts;
pub mod pdf;
pub mod prepare;

pub use decode::{
    ImageFormat, ImageInfo, MAX_PIXELS, decode_first_frame, decode_frame_with_cap, decode_frames,
    decode_frames_each_with_cap, decode_frames_with_cap, image_info, image_info_with_cap,
    sniff_image,
};
pub use image::{GrayImage, RgbImage};
pub use pdf::{PageText, PdfDocument, REFERENCE_DPI};
pub use prepare::{
    MODEL_JPEG_QUALITY, Tile, encode_jpeg, encode_jpeg_gray, encode_png, encode_png_gray,
    model_image, resize_long_edge, tile_tall, to_gray,
};
