//! `PNG.load(bytes)` (pdf-lib `utils/png.ts`): the first frame decoded to
//! RGBA8 (`UPNG.toRGBA8`: palettes and transparency expanded, 16-bit samples
//! reduced to their high byte) and split into an RGB channel and, when any
//! pixel is not opaque, an alpha channel. `wf-documents` embeds through this
//! decoder too.

/// A decoded PNG frame.
pub struct DecodedPng {
    pub width: u32,
    pub height: u32,
    /// Three bytes per pixel.
    pub rgb: Vec<u8>,
    /// One byte per pixel, `None` when every pixel is opaque.
    pub alpha: Option<Vec<u8>>,
}

/// `PNG.load(bytes)`; the error text is the decoder's.
pub fn decode(bytes: &[u8]) -> Result<DecodedPng, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    if reader
        .info()
        .animation_control()
        .is_some_and(|a| a.num_frames > 1)
    {
        return Err("Animated PNGs are not supported".into());
    }
    let mut buffer = vec![0; reader.output_buffer_size().ok_or("PNG is too large")?];
    let frame = reader.next_frame(&mut buffer).map_err(|e| e.to_string())?;
    let data = &buffer[..frame.buffer_size()];
    let pixels = (frame.width * frame.height) as usize;
    let mut rgb = Vec::with_capacity(pixels * 3);
    let mut alpha = Vec::with_capacity(pixels);
    let channels = frame.color_type.samples();
    for pixel in data.chunks(channels) {
        match frame.color_type {
            png::ColorType::Grayscale => {
                rgb.extend_from_slice(&[pixel[0], pixel[0], pixel[0]]);
                alpha.push(255);
            }
            png::ColorType::GrayscaleAlpha => {
                rgb.extend_from_slice(&[pixel[0], pixel[0], pixel[0]]);
                alpha.push(pixel[1]);
            }
            png::ColorType::Rgb => {
                rgb.extend_from_slice(&pixel[..3]);
                alpha.push(255);
            }
            png::ColorType::Rgba => {
                rgb.extend_from_slice(&pixel[..3]);
                alpha.push(pixel[3]);
            }
            png::ColorType::Indexed => return Err("unexpanded palette".into()),
        }
    }
    let has_alpha = alpha.iter().any(|a| *a < 255);
    Ok(DecodedPng {
        width: frame.width,
        height: frame.height,
        rgb,
        alpha: has_alpha.then_some(alpha),
    })
}

/// The frame size from the header, read without decoding any pixels (the
/// Flow publisher budgets decoded pixels before it decodes: WF-13, QF-4553).
pub fn dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let reader = decoder.read_info().map_err(|e| e.to_string())?;
    let info = reader.info();
    Ok((info.width, info.height))
}
