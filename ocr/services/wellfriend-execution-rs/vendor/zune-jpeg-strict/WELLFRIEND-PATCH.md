Upstream: zune-jpeg 0.5.15, https://github.com/etemesi254/zune-image/tree/dev/crates/zune-jpeg

The source is copied from the installed Cargo registry; upstream licenses are retained. Production execution uses the native Rust library without a command-line or legacy worker fallback.

Strict entropy completion patch: remember how many buffered bits are synthesized after a JPEG marker. Huffman lookahead may use padding, but consuming these bits sets an exhaustion flag. Strict baseline and progressive scan completion refuse an exhausted scan instead of rendering substituted pixels. Non-strict library behavior remains available to upstream callers; Wellfriend's structural gate always requests strict mode. Marker/restart reset clears buffered synthetic bits while preserving the exhaustion flag for the current decode.

Enforcement: native_pdf_jpeg.rs includes valid baseline/progressive RGB/grayscale images, truncation with an appended EOI, resource limits, header mismatches and output cleanup. This finite profile does not establish universal image or PDF fidelity.

## Native integer parity feature

This software is based in part on the work of the Independent JPEG Group.
The new `wellfriend-integer-parity` feature adapts reference IDCT, YCbCr color conversion and fancy upsampling in Rust. It uses an i64 workspace for dequantized i32 input, leaves input coefficients unchanged, uses declared component widths at padded edges, and uses box expansion for chroma widths at most two. Both the inspector and Hayro share the feature through the document-jobs dependency. SIMD selection cannot bypass the reference arithmetic. Existing strict entropy checks remain enabled. Other upstream decoder features retain their original selection. No C library, Python worker or CLI engine is used in native runtime.

Reference: libjpeg-turbo commit `3a0fd7c23e9161b3630240b8615eef054bf3ad83`; source URLs:

- https://github.com/libjpeg-turbo/libjpeg-turbo/blob/3a0fd7c23e9161b3630240b8615eef054bf3ad83/src/jidctint.c (sha256 4ba1bd508d16b3b0d5849a7e7b9dcab79c24cd1701edb054605ef47f5ef8f239)
- https://github.com/libjpeg-turbo/libjpeg-turbo/blob/3a0fd7c23e9161b3630240b8615eef054bf3ad83/src/jdcolor.c (sha256 68eb80f217675a4d357001b107307d77f57e69fdd26bd9f2e07a9730790a54a3)
- https://github.com/libjpeg-turbo/libjpeg-turbo/blob/3a0fd7c23e9161b3630240b8615eef054bf3ad83/src/jdsample.c (sha256 293635c9131416845a581e572f6d03645959d5463b2614ca093f952d632102ac)
- https://github.com/libjpeg-turbo/libjpeg-turbo/blob/3a0fd7c23e9161b3630240b8615eef054bf3ad83/README.ijg (sha256 75815e3bf6484201a3c3d17a1bbf10f2e8e3237f84df10a2357ea896db2a81d6)

The reference README.ijg is included unmodified. Original source notices are retained above the adapted kernels; the upstream zune MIT/Apache/Zlib notices remain. This feature is a development parity profile with bounded synthetic proof, not universal JPEG or platform acceptance.

The unchanged upstream `do_idct_test2` coefficients (DC=255, AC[63]=-256,
unit quantization) have a distinct exact expectation under the new profile.
`coefficient-reference.raw` is captured from actual PDFium decoding of the
single-MCU `representations/tests/fixtures/jpeg-coefficient-reference.jpg`.
Its SHA-256 is 28907682f575300b31c55589097a1b7f7da67c7c24373619580f8b5e17690eb2.
The original scalar assertion remains for default upstream features. The parity
assertion requires all 64 reference samples exactly; both feature suites are run.
The isolated original oracle independently rechecks the fixed reference stream
and bytes. The Rust inspector separately decodes that same fixed JPEG.

The parity feature also tracks declared component height. Before expanding a
row at the lower boundary, it uses the current row as the lower neighbor rather
than a reconstructed padded MCU row. This matters for even-height 4:2:0 images:
their final output row includes that lower neighbor. The actual source oracle
includes fixed 10x6, 8x8, 16x24 and 32x24 baseline/progressive cases in all three
sampling layouts, retaining the previous odd-height and small-width cases.
