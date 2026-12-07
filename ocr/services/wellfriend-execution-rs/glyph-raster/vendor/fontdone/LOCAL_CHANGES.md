# Local TrueType instruction repairs

The upstream fontdone 2.14.3 files and crate checksum are recorded in
upstream-files.sha256.json. Upstream licenses and notices are retained.
No C source, C engine or system font bytes are included.

Only src/tt/hinter/exec.rs, mod.rs and zone.rs are changed. The repairs follow
the original FreeType instruction behavior at immutable commit
b08a2eb0dd37f4a6c886fa5b0ecf5b3e1d27aac7:
https://chromium.googlesource.com/chromium/src/third_party/freetype2/+/b08a2eb0dd37f4a6c886fa5b0ecf5b3e1d27aac7/src/truetype/ttinterp.c

- SPVTL/SFVTL preserve original operand order, zone selection and invalid-reference errors.
- SDPVTL updates both the original-coordinate dual vector and current-coordinate projection vector, including the original coincident-point rule.
- FLIPPT/FLIPRGON/FLIPRGOFF mutate the curve tag, preserve touch flags and honor the v40 compatibility guard. Curve tags survive hinted-outline publication.
- SLOOP refuses negative counts and retains the original 16-bit loop cap.

The glyph crate's original_hint_invariants integration test covers instruction
state and malformed operands. Actual C-original glyph bitmaps are required
separately; those fonts and the original engine are isolated test inputs.
The upstream library test target cannot be used as a full upstream test claim:
the distributed crate lacks its original test font assets.
