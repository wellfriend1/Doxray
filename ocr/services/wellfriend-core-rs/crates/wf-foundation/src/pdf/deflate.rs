//! `pako.deflate(bytes)` (pako 1.0.11, the version pdf-lib 1.17.1 bundles):
//! a zlib stream at the default level (6), 15 window bits, memory level 8 and
//! the default strategy. pako is a port of zlib 1.2.8 and writes the same
//! bytes as the C library at those settings, so this calls the bundled zlib
//! (`libz-sys`, built from source) rather than `flate2`, whose `zlib-rs` and
//! `miniz_oxide` back ends choose other matches and blocks.

use std::os::raw::c_int;

/// `pako.deflate(bytes)`.
pub fn deflate(bytes: &[u8]) -> Vec<u8> {
    // SAFETY: `compressBound` is a pure function of the length.
    let bound = unsafe { libz_sys::compressBound(bytes.len() as libz_sys::uLong) } as usize;
    let mut out = vec![0_u8; bound];
    let mut written = bound as libz_sys::uLongf;
    // SAFETY: `out` holds `written` writable bytes and `bytes` is a valid
    // slice; `compress2` writes at most `compressBound` bytes and reports the
    // length it used in `written`.
    let status = unsafe {
        libz_sys::compress2(
            out.as_mut_ptr(),
            &mut written,
            bytes.as_ptr(),
            bytes.len() as libz_sys::uLong,
            libz_sys::Z_DEFAULT_COMPRESSION as c_int,
        )
    };
    assert_eq!(status, libz_sys::Z_OK, "zlib compress2 failed");
    out.truncate(written as usize);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn digest(bytes: &[u8]) -> String {
        hex::encode(&Sha256::digest(bytes)[..8])
    }

    /// Outputs of `pako.deflate` (pako 1.0.11) for the same inputs.
    #[test]
    fn matches_pako() {
        let text = b"q\nBT\n0 0 0 rg\n/Helvetica-1234 12 Tf\nET\nQ\n".repeat(50);
        assert_eq!(deflate(&text).len(), 65);
        assert_eq!(digest(&deflate(&text)), "c3e5296fb85a7903");
        let flat = vec![7_u8; 5_000_000];
        assert_eq!(digest(&deflate(&flat)), "3b4dac58bec6ed3e");
        assert_eq!(hex::encode(deflate(b"")), "789c030000000001");
    }
}
