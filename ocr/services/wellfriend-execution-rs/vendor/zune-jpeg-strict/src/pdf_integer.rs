// This software is based in part on the work of the Independent JPEG Group.
// Native Rust adaptation of jidctint.c, jdcolor.c and jdsample.c at
// libjpeg-turbo 3a0fd7c23e9161b3630240b8615eef054bf3ad83. See README.ijg and WELLFRIEND-PATCH.md.
// Changes: widened integer workspace, Rust slices, reference rounding,
// declared component width, and feature-gated dispatch. No legacy runtime.
// This file was part of the Independent JPEG Group's software:
// Copyright (C) 1991-1998, Thomas G. Lane.
// Modification developed 2002-2018 by Guido Vollbeding.
// libjpeg-turbo Modifications:
// Copyright (C) 2015, 2020, 2022, 2026, D. R. Commander.
// For conditions of distribution and use, see the accompanying README.ijg
// file.
// This file was part of the Independent JPEG Group's software:
// Copyright (C) 1991-1997, Thomas G. Lane.
// Modified 2011 by Guido Vollbeding.
// libjpeg-turbo Modifications:
// Copyright 2009 Pierre Ossman <ossman@cendio.se> for Cendio AB
// Copyright (C) 2009, 2011-2012, 2014-2015, 2022, 2024-2025, D. R. Commander.
// Copyright (C) 2013, Linaro Limited.
// For conditions of distribution and use, see the accompanying README.ijg
// file.
// This file was part of the Independent JPEG Group's software:
// Copyright (C) 1991-1996, Thomas G. Lane.
// libjpeg-turbo Modifications:
// Copyright 2009 Pierre Ossman <ossman@cendio.se> for Cendio AB
// Copyright (C) 2010, 2015-2016, 2022, 2024-2026, D. R. Commander.
// Copyright (C) 2015, Google, Inc.
// Copyright (C) 2019-2020, Arm Limited.
// For conditions of distribution and use, see the accompanying README.ijg
// file.
fn transform(s: [i64; 8]) -> [i64; 8] {
    let z1 = (s[2] + s[6]) * 4433;
    let t2 = z1 - s[6] * 15137;
    let t3 = z1 + s[2] * 6270;
    let t0 = (s[0] + s[4]) << 13;
    let t1 = (s[0] - s[4]) << 13;
    let x0 = t0 + t3;
    let x3 = t0 - t3;
    let x1 = t1 + t2;
    let x2 = t1 - t2;
    let z1 = s[7] + s[1];
    let z2 = s[5] + s[3];
    let z3 = s[7] + s[3];
    let z4 = s[5] + s[1];
    let z5 = (z3 + z4) * 9633;
    let t0 = s[7] * 2446 - z1 * 7373 - z3 * 16069 + z5;
    let t1 = s[5] * 16819 - z2 * 20995 - z4 * 3196 + z5;
    let t2 = s[3] * 25172 - z2 * 20995 - z3 * 16069 + z5;
    let t3 = s[1] * 12299 - z1 * 7373 - z4 * 3196 + z5;
    [
        x0 + t3,
        x1 + t2,
        x2 + t1,
        x3 + t0,
        x3 - t0,
        x2 - t1,
        x1 - t2,
        x0 - t3,
    ]
}
pub fn idct(input: &mut [i32; 64], output: &mut [i16], stride: usize) {
    let mut work = [0_i64; 64];
    for column in 0..8 {
        let values = core::array::from_fn(|row| i64::from(input[row * 8 + column]));
        for (row, value) in transform(values).into_iter().enumerate() {
            work[row * 8 + column] = (value + 1024) >> 11;
        }
    }
    for row in 0..8 {
        let values = core::array::from_fn(|column| work[row * 8 + column]);
        for (column, value) in transform(values).into_iter().enumerate() {
            output[row * stride + column] = (((value + 131072) >> 18) + 128).clamp(0, 255) as i16;
        }
    }
}
pub fn color<const CHANNELS: usize, const BGR: bool>(
    y: &[i16; 16],
    cb: &[i16; 16],
    cr: &[i16; 16],
    output: &mut [u8],
    pos: &mut usize,
) {
    for i in 0..16 {
        let yy = i32::from(y[i]);
        let cb = i32::from(cb[i]) - 128;
        let cr = i32::from(cr[i]) - 128;
        let r = (yy + ((91881 * cr + 32768) >> 16)).clamp(0, 255) as u8;
        let g = (yy + ((-22554 * cb - 46802 * cr + 32768) >> 16)).clamp(0, 255) as u8;
        let b = (yy + ((116130 * cb + 32768) >> 16)).clamp(0, 255) as u8;
        let index = *pos + i * CHANNELS;
        output[index] = if BGR { b } else { r };
        output[index + 1] = g;
        output[index + 2] = if BGR { r } else { b };
        if CHANNELS == 4 {
            output[index + 3] = 255;
        }
    }
    *pos += 16 * CHANNELS;
}
pub fn horizontal(input: &[i16], _: &[i16], _: &[i16], _: &mut [i16], output: &mut [i16]) {
    horizontal_width(input, output, input.len());
}
fn horizontal_width(input: &[i16], output: &mut [i16], width: usize) {
    assert_eq!(output.len(), input.len() * 2);
    for index in 0..input.len() {
        let i = index.min(width - 1);
        let sample = input[i];
        if width <= 2 {
            output[index * 2] = sample;
            output[index * 2 + 1] = sample;
            continue;
        }
        let left = input[i.saturating_sub(1)];
        let right = input[(i + 1).min(width - 1)];
        output[index * 2] = (3 * sample + left + 1) >> 2;
        output[index * 2 + 1] = (3 * sample + right + 2) >> 2;
    }
}
pub fn vertical(input: &[i16], near: &[i16], far: &[i16], _: &mut [i16], output: &mut [i16]) {
    assert_eq!(output.len(), input.len() * 2);
    for i in 0..input.len() {
        output[i] = (3 * input[i] + near[i] + 1) >> 2;
        output[i + input.len()] = (3 * input[i] + far[i] + 2) >> 2;
    }
}
pub fn hv(input: &[i16], near: &[i16], far: &[i16], _: &mut [i16], output: &mut [i16]) {
    hv_width(input, near, far, output, input.len());
}
fn hv_width(input: &[i16], near: &[i16], far: &[i16], output: &mut [i16], width: usize) {
    assert_eq!(output.len(), input.len() * 4);
    for (row, other) in [near, far].into_iter().enumerate() {
        for index in 0..input.len() {
            let i = index.min(width - 1);
            if width <= 2 {
                output[row * input.len() * 2 + index * 2] = input[i];
                output[row * input.len() * 2 + index * 2 + 1] = input[i];
                continue;
            }
            let sum = 3 * input[i] + other[i];
            let left = i.saturating_sub(1);
            let right = (i + 1).min(width - 1);
            output[row * input.len() * 2 + index * 2] =
                (3 * sum + 3 * input[left] + other[left] + 8) >> 4;
            output[row * input.len() * 2 + index * 2 + 1] =
                (3 * sum + 3 * input[right] + other[right] + 7) >> 4;
        }
    }
}
pub fn upsample(
    width: usize,
    ratio: crate::components::SampleRatios,
    original: crate::components::UpSampler,
    input: &[i16],
    near: &[i16],
    far: &[i16],
    scratch: &mut [i16],
    out: &mut [i16],
) {
    match ratio {
        crate::components::SampleRatios::H => horizontal_width(input, out, width),
        crate::components::SampleRatios::HV => hv_width(input, near, far, out, width),
        crate::components::SampleRatios::V => vertical(input, near, far, scratch, out),
        _ => original(input, near, far, scratch, out),
    }
}
