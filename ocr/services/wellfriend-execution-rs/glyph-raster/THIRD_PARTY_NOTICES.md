# Native glyph kernel provenance

This bounded Rust kernel uses a local fontdone 2.14.3 copy, the pure Rust migration of FreeType
font loading, hinting, outlines and rasterization. The package has no C build or
runtime engine. Its FTL is retained verbatim in FTL.TXT.

The upstream file/checksum inventory and narrow TrueType instruction repairs
are recorded in vendor/fontdone/upstream-files.sha256.json and LOCAL_CHANGES.md.
The repaired interpreter is selected directly by the domain-local manifest.

Portions of this software are copyright © 1996-2026 The FreeType Project
(https://freetype.org). All rights reserved.

The native instant LCD filter follows FreeType's per-span contribution rounding
from immutable commit b08a2eb0dd37f4a6c886fa5b0ecf5b3e1d27aac7, as pinned by
PDFium chromium/7891. Source: https://chromium.googlesource.com/chromium/src/third_party/freetype2/+/b08a2eb0dd37f4a6c886fa5b0ecf5b3e1d27aac7/src/smooth/ftsmooth.c

The grayscale gamma table and RGB alpha arithmetic are adapted from PDFium's
chromium/7891 core/fxge/cfx_renderdevice.cpp and core/fxge/dib/fx_dib.h.
Copyright 2016 and 2014 The PDFium Authors, respectively. The BSD license is
retained in LICENSE-PDFium.
Source: https://pdfium.googlesource.com/pdfium/+/refs/heads/chromium/7891/core/fxge/cfx_renderdevice.cpp

The large-glyph path module translates the original float32 cubic subdivision,
integer quadratic-to-cubic conversion and Liang-Barsky clipping from PDFium's
chromium/7891 third_party/agg23 sources. The original AGG 2.3 permission and
copyright notice are retained in src/path.rs. Sources:
https://pdfium.googlesource.com/pdfium/+/refs/heads/chromium/7891/third_party/agg23/agg_curves.cpp
https://pdfium.googlesource.com/pdfium/+/refs/heads/chromium/7891/third_party/agg23/agg_clip_liang_barsky.h

The bounded, preflighted edge rasterization uses agg-rust 1.0.2 with default
optional features disabled. Its Rust-port BSD license is retained verbatim in
LICENSE-AGG. Source: https://github.com/larsbrubaker/agg-rust

The C FreeType build and original Python/PDFium renderer are isolated test
oracles. They are not linked, called or deployed by this library. Test fonts
retain their own licenses; no Windows/system/font binary is included here.
The current production renderer is unchanged. This kernel alone does not prove
font-pack rights, all standard-font styles, complete path/paint behavior, PDF readiness,
target-platform execution or whole-process resource bounds.
