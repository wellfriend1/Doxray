# Local changes

Modified for Wellfriend native PDF text receiving on 2026-10-07. Original licenses and copyright notices are retained. The immutable initial package manifest is upstream-files.sha256.json; received-files.sha256.json binds this local implementation to the published originals. No font binaries, CLI engines or system-font lookup are added.

- src/fine/highp/mod.rs
- src/fine/lowp/mod.rs
- src/fine/mod.rs

The Hayro device accepts an explicit fallible glyph callback, static paint clipping and original float32 text positions. The interpreter exposes raw resolved outline/font metadata. Vello adds alpha glyph masks with original RGB integer blending. These patches are confined to the new worker dependency graph.
