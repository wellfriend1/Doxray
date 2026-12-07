//! A minimal sRGB ICC v2.1 display profile, generated in code (no shipped
//! file), for the PDF/A-2b OutputIntent: D50 PCS, the D50-adapted sRGB
//! primaries and the IEC 61966-2-1 transfer curve sampled at 256 points.

const TRC_POINTS: usize = 256;

fn s15(v: f64) -> [u8; 4] {
    ((v * 65536.0).round() as i32).to_be_bytes()
}

fn xyz(x: f64, y: f64, z: f64) -> Vec<u8> {
    let mut t = b"XYZ \0\0\0\0".to_vec();
    for v in [x, y, z] {
        t.extend(s15(v));
    }
    t
}

fn desc(text: &str) -> Vec<u8> {
    let mut t = b"desc\0\0\0\0".to_vec();
    t.extend(((text.len() + 1) as u32).to_be_bytes());
    t.extend(text.as_bytes());
    t.push(0);
    t.extend([0u8; 4]); // Unicode language code
    t.extend([0u8; 4]); // Unicode count
    t.extend([0u8; 2]); // ScriptCode code
    t.push(0); // ScriptCode count
    t.extend([0u8; 67]);
    t
}

fn text(text: &str) -> Vec<u8> {
    let mut t = b"text\0\0\0\0".to_vec();
    t.extend(text.as_bytes());
    t.push(0);
    t
}

fn srgb_curve() -> Vec<u8> {
    let mut t = b"curv\0\0\0\0".to_vec();
    t.extend((TRC_POINTS as u32).to_be_bytes());
    for i in 0..TRC_POINTS {
        let x = i as f64 / (TRC_POINTS - 1) as f64;
        let y = if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        };
        t.extend(((y * 65535.0).round() as u16).to_be_bytes());
    }
    t
}

/// The profile bytes.
pub fn srgb_profile() -> Vec<u8> {
    let curve = srgb_curve();
    // (signature, data); the three TRC tags share one curve.
    let tags: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"desc", desc("sRGB IEC61966-2.1")),
        (b"cprt", text("Public domain")),
        (b"wtpt", xyz(0.9642, 1.0, 0.8249)),
        (b"rXYZ", xyz(0.436_074_7, 0.222_504_5, 0.013_932_2)),
        (b"gXYZ", xyz(0.385_064_9, 0.716_878_6, 0.097_104_5)),
        (b"bXYZ", xyz(0.143_080_4, 0.060_616_9, 0.714_173_3)),
        (b"rTRC", curve.clone()),
        (b"gTRC", curve.clone()),
        (b"bTRC", curve),
    ];
    let table_len = 4 + 12 * tags.len();
    let mut data: Vec<u8> = Vec::new();
    let mut entries: Vec<([u8; 4], u32, u32)> = Vec::new();
    let mut shared_trc: Option<(u32, u32)> = None;
    for (sig, body) in &tags {
        let is_trc = sig.ends_with(b"TRC");
        if is_trc && let Some((offset, len)) = shared_trc {
            entries.push((**sig, offset, len));
            continue;
        }
        let offset = (128 + table_len + data.len()) as u32;
        entries.push((**sig, offset, body.len() as u32));
        if is_trc {
            shared_trc = Some((offset, body.len() as u32));
        }
        data.extend(body);
        while !data.len().is_multiple_of(4) {
            data.push(0);
        }
    }
    let size = (128 + table_len + data.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend(size.to_be_bytes());
    out.extend([0u8; 4]); // preferred CMM
    out.extend(0x0210_0000u32.to_be_bytes()); // version 2.1
    out.extend(b"mntr");
    out.extend(b"RGB ");
    out.extend(b"XYZ ");
    for v in [2000u16, 1, 1, 0, 0, 0] {
        out.extend(v.to_be_bytes());
    }
    out.extend(b"acsp");
    out.extend([0u8; 4]); // platform
    out.extend([0u8; 4]); // flags
    out.extend([0u8; 4]); // manufacturer
    out.extend([0u8; 4]); // model
    out.extend([0u8; 8]); // attributes
    out.extend([0u8; 4]); // rendering intent: perceptual
    for v in [0.9642, 1.0, 0.8249] {
        out.extend(s15(v)); // PCS illuminant D50
    }
    out.extend([0u8; 4]); // creator
    out.extend([0u8; 44]); // profile ID (v4 only) and reserved
    debug_assert_eq!(out.len(), 128);
    out.extend((tags.len() as u32).to_be_bytes());
    for (sig, offset, len) in entries {
        out.extend(sig);
        out.extend(offset.to_be_bytes());
        out.extend(len.to_be_bytes());
    }
    out.extend(data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_header_and_tag_table_are_valid() {
        let p = srgb_profile();
        assert!(p.len() < 4096, "{} bytes", p.len());
        let u32_at = |i: usize| u32::from_be_bytes(p[i..i + 4].try_into().unwrap());
        assert_eq!(u32_at(0) as usize, p.len());
        assert_eq!(&p[12..24], b"mntrRGB XYZ ");
        assert_eq!(&p[36..40], b"acsp");
        assert_eq!(u32_at(8), 0x0210_0000);
        let count = u32_at(128) as usize;
        assert_eq!(count, 9);
        let mut sigs = Vec::new();
        for i in 0..count {
            let at = 132 + 12 * i;
            let (offset, len) = (u32_at(at + 4) as usize, u32_at(at + 8) as usize);
            assert_eq!(offset % 4, 0);
            assert!(offset + len <= p.len());
            sigs.push(String::from_utf8(p[at..at + 4].to_vec()).unwrap());
            let kind = &p[offset..offset + 4];
            assert!([&b"desc"[..], b"text", b"XYZ ", b"curv"].contains(&kind));
        }
        assert_eq!(
            sigs,
            [
                "desc", "cprt", "wtpt", "rXYZ", "gXYZ", "bXYZ", "rTRC", "gTRC", "bTRC"
            ]
        );
        assert_eq!(srgb_profile(), p);
    }

    #[test]
    fn transfer_curve_is_monotonic_srgb() {
        let c = srgb_curve();
        let v: Vec<u16> = c[12..]
            .chunks(2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
            .collect();
        assert_eq!(v.len(), 256);
        assert_eq!((v[0], v[255]), (0, 65535));
        assert!(v.windows(2).all(|w| w[0] <= w[1]));
        // Mid grey 128/255 is about 21.6% linear.
        assert!((f64::from(v[128]) / 65535.0 - 0.2158).abs() < 0.002);
    }
}
