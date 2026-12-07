# Local changes

hayro-syntax 0.7.2 as published on crates.io (`.cargo_vcs_info.json` names the
upstream commit), vendored for the OCR engine on 2026-10-31 through the OCR
workspace's `[patch.crates-io]` (services/wellfriend-ocr-rs/Cargo.toml), and
patched into the native PDF renderer's and the tools worker's graphs on
2026-11-01 (their `tests/hostile_pdf.rs` pin the behaviour). The standalone
`representations` root does not patch it in (that root does not build: it
lacks the lopdf patch its document-jobs dependency needs). Original licenses and notices are retained;
the published `Cargo.lock` is dropped (a path dependency does not use it).
Every change is marked `Wellfriend local change` in the source.

- `src/page.rs` (`resolve_pages`): the page tree is walked iteratively and
  each indirect node is visited once, backported from upstream 0.8.0. Before,
  a cyclic `/Kids` overflowed the stack and a tree whose nodes share their
  kids expanded exponentially (a 1.4 KB file with 24 shared levels took
  5.5 GB and was killed).
- `src/filter/mod.rs`, `src/object/stream.rs`: `MAX_DECODED_BYTES`
  (256 MiB) per filter stage and `MAX_IMAGE_PIXELS` (60 megapixels, the
  OCR intake rule of architecture §5.2) for an image's declared size,
  checked before decoding.
- `src/filter/lzw_flate.rs`, `src/filter/run_length.rs`: Flate (both
  decoders), LZW and RunLength stop as soon as their output passes the cap,
  and a Flate stream over the cap is not retried by the fallback decoder.
- `src/filter/dct.rs`, `src/filter/jpx.rs`, `src/filter/jbig2.rs`,
  `src/filter/ccitt.rs`: the encoded image size is checked against
  `MAX_IMAGE_PIXELS` before pixels are decoded.

A stream or image over a cap fails to decode, which hayro already handles
(the object is skipped with a warning); the OCR page renders without it.
