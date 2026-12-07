# Local changes

Modified for Wellfriend native PDF text receiving on 2026-10-07. Original licenses and copyright notices are retained. The immutable initial package manifest is upstream-files.sha256.json; received-files.sha256.json binds this local implementation to the published originals. No font binaries, CLI engines or system-font lookup are added.

- src/lib.rs
- src/renderer.rs

The Hayro device accepts an explicit fallible glyph callback, static paint clipping and original float32 text positions. The interpreter exposes raw resolved outline/font metadata. Vello adds alpha glyph masks with original RGB integer blending. These patches are confined to the new worker dependency graph.

Native-text-v2 adds src/image_grid.rs and a private renderer call for axis-aligned, nearest-neighbor image destination sampling. PDFium chromium/7891's CFX_AggImageRenderer uses the outer integer destination rectangle; CStretchEngine maps its pixel centers into source coordinates. This rule is adapted in Rust with no PDFium runtime. General transforms, interpolated images and Type3 images retain their existing path. The original upstream and native-text-v1 received manifests are retained; image-grid-files.sha256.json describes the new revision. LICENSE-PDFIUM and the parent THIRD_PARTY_NOTICES.md retain original attribution and exact license.

The native profile also maps fractional page dimensions to the integer output bitmap dimensions, matching the actual original pypdfium2 FPDF_RenderPageBitmap call. The old nominal-scale default path is unchanged. The first debug PAGE_RENDER passed after grid alignment but THUMBNAIL still differed until this page-to-device matrix was corrected; both failed and corrected probe artifacts are retained outside this source tree.

The retained small match-sized image pages also require CStretchEngine's fixed16 separable area reduction and automatic small-image bilinear option. Opaque axis-aligned native-profile images use that bounded Rust sampler; horizontal quantization happens before vertical quantization. Original source channel count is retained, and intermediate plus output bytes are capped at128MiB. Allocation/format refusal aborts the page; this cap does not establish a whole-process memory bound. The larger nearest-neighbor destination path and general/alpha/interpolated/Type3 paths are unchanged. The first broader failed comparison remains immutable; all original image cases remain required.
