# Changelog

## 0.2.0

- Mirror refreshed from the wellfriend monorepo (`fix/prerelease-phase1` at `d7e8671f5`); every mirrored file is byte-equal to it.
- New in the editor (QF-9400..9404): page menu moves (first, earlier, later, last, to a position) and Duplicate page; page-rail
  drag and drop with edge scrolling; Hand tool and Space make the wheel scroll, Ctrl/Cmd + wheel zooms in every tool, Shift + wheel
  scrolls sideways; pointer, scroll and zoom input applied once per frame; edits run through an atomic queue, page-structure edits
  are checked against the expected page sizes and rolled back when wrong, and a save checks the produced bytes look like a PDF.
  New files: `pdf-studio-page-menu.ts`, `pdf-studio-wheel.ts`, `pdf-studio-edit-guard.ts`, `use-pdf-studio-page-actions.ts`.
- Engine pin `0.1.0-cf772f4ee174` (was `0.1.0-b89a63a1c8d9`), equal to the monorepo's `shared/editor-engine-pin.json` and
  `shared/wellfriendpdf-sdk-pin.json`. The engine adds `sourceFontCoverage`, `fallbackFontIds` and the `addSourceText` operation
  (documented in README.md as optional, feature-detected capabilities; Studio does not call them yet) and script-aware font
  fallback stacks.
- `@/lib/browser-request` is now a shim over the host's `request`, so the signing adapters go through `StudioHost.request`
  (the mirrored copy that called `fetch` is no longer shipped).
- Tests: `pnpm test` runs the monorepo's PDF Studio interaction tests (mirrored unchanged as `scripts/pdf-studio-interaction-tests.ts`)
  and `test/package-boundary.test.mjs` (mirror completeness, every import resolves inside the package or to a declared dependency,
  no `next/*` or app transport outside the shims, tsconfig and bundler aliases agree, engine pins agree, optional byte-equality with
  a monorepo checkout, and the built bundle).
- One alias map (`scripts/aliases.mjs`) for the bundle, the demo and the tests; `README.md` (it was listed in `files` but missing).

## 0.1.0

- First release of PDF Studio as a package of the wellfriendpdf SDK (`@wellfriendpdf/editor`).
- `src/` mirrors the wellfriend monorepo's editor component and the website UI kit and helper modules it imports (130 files, same layout);
  engine pinned to `0.1.0-b89a63a1c8d9` (`shared/editor-engine-pin.json`, identical to the monorepo's pin).
- Host seam (`StudioHost`: request, Link, router, paths) with a plain browser default; `src/shims/` replaces `next/link` and the prefill reads.
- Document-structure dialog: form fields (create, edit, delete), bookmarks, document properties, links.
- Standalone demo (`demo/`) that opens a PDF from disk without a backend.
