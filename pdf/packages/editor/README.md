# @wellfriendpdf/editor: PDF Studio for the wellfriendpdf SDK

The ready-made PDF editor of Wellfriend as a React package: open a PDF, edit its text, images, shapes and annotations,
reorder, duplicate, rotate and insert pages, fill and sign, read scanned pages with OCR, edit form fields, bookmarks,
properties and links, download or save. It is the same code the Wellfriend website runs: `src/` is a byte-equal mirror of the
wellfriend monorepo's editor component (see `COMPONENT.md`), so a change made there reaches this package with one sync.

## What you get

| Export | Notes |
| --- | --- |
| `PdfStudio` (also `PdfStudioEditor`) | The editor. Props below. |
| `StudioHostProvider`, `useStudioHost`, `plainStudioHost`, `studioRequest`, `StudioLink` | The seam to your site (below). |
| `PdfStudioStructureDialog` | Form fields, bookmarks, properties and links of a saved document. |
| `@wellfriendpdf/editor/styles.css` | Tailwind utilities used by the editor plus the Wellfriend design tokens (no preflight; your reset stays). |
| `@wellfriendpdf/editor/engine-pin.json` | The pinned engine: version, commit, SHA-256 of each file. |
| `@wellfriendpdf/editor/stage-engine` | `stage-editor-engine.mjs`: verifies and copies the pinned engine next to your static files. |

## Editing features

Everything the website's PDF Studio does, including (0.2.0):

- **Page menu** (right-click a page in the rail or on the canvas): Move to first, Move earlier, Move later, Move to last, Move to
  position (asks for a page number), Duplicate page, plus rotate, insert blank or PDF, extract and delete. Moves that change
  nothing are disabled.
- **Drag and drop in the page rail**: a dragged page lands before or after the page it is dropped on; the rail scrolls when the
  pointer nears its edges.
- **Wheel and trackpad**: with the Hand tool or while Space is held the wheel scrolls the page (it never zooms); Ctrl/Cmd + wheel
  and a pinch zoom in every tool; Shift + wheel scrolls sideways; a trackpad's smooth scroll scrolls while a mouse notch still
  zooms in the editing tools.
- **Per-frame input**: pointer moves on the canvas overlay, scroll positions and wheel zoom steps are applied once per animation
  frame (zoom steps multiply, so none is lost), which keeps dragging and zooming smooth on large pages.
- **Checked edits**: edits run one at a time through an atomic queue; after a page-structure edit (move, duplicate/insert,
  delete) the engine's page count, order and sizes are compared with what the edit must have done, and a wrong result is rolled
  back to the step before and reported; before a save the produced bytes must look like a PDF (header, trailer, real size); a
  save waits for the running edit and holds new ones until it has read the document.

## Install

1. Add the package (built from this repository: `pnpm install && pnpm build` in `packages/editor`).
2. Stage the engine next to your static files: `node node_modules/@wellfriendpdf/editor/scripts/stage-editor-engine.mjs --target <public>/editor-engine`
   (`--source DIR` or `WELLFRIEND_EDITOR_ENGINE_DIR` names the folder with the pinned build). It checks the SHA-256 of both files and
   fails when no verified copy exists. Serve the folder at `/editor-engine/` (`pdf-editor-worker.js`, `wellfriendpdf_editor_wasm.js`,
   `wellfriendpdf_editor_wasm_bg.wasm`; requests carry `?v=<engine version>`). The bundle already carries the pinned version.
3. Import `@wellfriendpdf/editor/styles.css`. Retheme by overriding the CSS variables (`--wf-control-radius`, `--border-default`,
   `--bg-elevated`, `--brand`, ...).
4. Wrap the editor in a host and render it.

```tsx
import { PdfStudio, StudioHostProvider, plainStudioHost } from "@wellfriendpdf/editor";
import "@wellfriendpdf/editor/styles.css";

<StudioHostProvider host={plainStudioHost}>
  <div className="wf-studio-root" style={{ height: "100vh" }}>
    <PdfStudio documentId="" versionId="" versionNumber={1} title={file.name}
      local={{ file, signInHref: "/sign-in", signUpHref: "/sign-up", backHref: "/" }} />
  </div>
</StudioHostProvider>
```

## The host interface

```ts
type StudioHost = {
  request(input: RequestInfo | URL, init?: RequestInit): Promise<Response>; // API calls, with your credentials
  Link: ForwardRefExoticComponent<AnchorProps & RefAttributes<HTMLAnchorElement>>; // every anchor
  router: { push(href: string): void; replace(href: string): void; refresh(): void };
  paths: { document(id: string): string; editor(id: string): string }; // your pages for a document
};
```

With no provider the defaults are `fetch`, `<a>` and `window.location`. Inside the package the website modules the editor
imports are replaced by shims (`src/shims/`): `next/link` renders `host.Link`; `@/lib/browser-request` (the signing adapters'
transport) is `host.request`; the three prefill reads (account, billing address, organisations) are `host.request` calls.
The package contains no `next/*` import and no website API client; its UI kit is bundled (`src/components/ui`, mirrored from the
website), not taken from your app. `test/package-boundary.test.mjs` checks this on every run.

Known limit: some editor reads still use the browser's `fetch` with same-origin paths instead of `host.request` (document
metadata and content, drafts, stored fonts, prefill snippets, the AI-processing consent read, the font catalogs). A host that
serves the editor's API from another origin needs same-origin proxies for those paths until the monorepo routes them
through the host (tracked in `COMPONENT.md`).

## Props

| Prop | Type | Meaning |
| --- | --- | --- |
| `documentId` | `string` | The saved document (empty for a local file). |
| `versionId` | `string` | The version to open; saves create a new version. |
| `versionNumber` | `number` | Shown in the command bar. |
| `title` | `string` | The document title (and the download name). |
| `local` | `{ file, signInHref, signUpHref, backHref } \| null` | A PDF from the person's browser: edits stay in the browser, download works, Save and Share send the person to `signInHref`. |

## What your backend provides

| Feature | Needs |
| --- | --- |
| Open, edit, download a local file | nothing (the engine runs in the browser) |
| Open a saved document | `GET /api/documents/:id` and `/api/documents/:id/content?versionId=` |
| Save, structure edits | `POST /api/document-platform/editor/documents/:id/pdf-session` and `.../pdf-sessions/:id/{operation-lists,links,metadata,bookmarks,form-fields...}` |
| Signing and signature requests | the document-platform signature routes the signing adapters call; without them the certificate tools stay disabled |
| OCR for scanned pages | the OCR API (`/api/ocr/v1`) |
| Share links | `POST /api/document-platform/links` |
| Library fonts | `/editor-fonts/catalog.json` and the font files (without them the editor uses the engine's built-in faces) |

## Engine capabilities (optional)

The pinned engine (`0.1.0-cf772f4ee174`) adds three text and font operations. PDF Studio 0.2.0 does **not** call them yet; they
are capabilities of the engine module you stage, for integrations that drive the engine directly and for a later Studio
release. Treat them as optional and feature-detect, since an older staged engine lacks them:

| Capability | Detect | Use |
| --- | --- | --- |
| `PdfEditorSession.sourceFontCoverage(page, resource, text)` | `typeof session.sourceFontCoverage === "function"` | JSON `{reusable, missing[], error}`: can this page font set this text? Ask before offering "use the document's font". |
| `fallbackFontIds(text)` | `typeof engine.fallbackFontIds === "function"` (module export of `wellfriendpdf_editor_wasm.js`) | JSON array of library font ids the text needs by script (Devanagari, Bengali, Arabic, ...); register them before `addText` / `replaceText`. |
| `addSourceText` operation | the two exports above exist (same engine build); an older engine refuses the unknown operation | Adds text in a font the page already carries (`resource` from `textLayout(page).fonts`, only `reusable: true` fonts); optional seeded `jitter` for handwriting fonts. Refused with `EDITOR_FONT_GLYPH_MISSING` or `EDITOR_TEXT_OVERFLOW`. |

The same engine also sets missing characters in a stack of script fallbacks for `addText` / `replaceText` (characters no face can
draw are reported in `OperationReport.notes`), and `textLayout(page).fonts` now reports `type3`, `symbolic`, `handwriting`,
`weight` and `reusable`. CJK has no fallback face. The engine source of these changes is the `engine-fonts` branch (PR #2).

## Build and test (on the VM, not in CI)

```
pnpm install
pnpm typecheck        # tsc, strict
pnpm build            # dist/index.js (esbuild, peers external) + dist/styles.css (Tailwind v4)
pnpm test             # the monorepo's PDF Studio interaction tests (mirrored) + the package boundary checks
WELLFRIEND_CHECKOUT=/path/to/wellfriend pnpm test   # also: the mirror and pins are byte-equal to that checkout
pnpm demo:build && pnpm stage-engine                # standalone demo in demo/dist (node demo/serve.mjs to serve it)
```

All aliases (`@/...` to `src/...` and the shims) live in `scripts/aliases.mjs`, shared by the bundle, the demo and the tests;
`tsconfig.json` repeats them for the type checker (a test keeps the two equal).

## Keeping it in step

The source is the monorepo (`COMPONENT.md`): change the editor there, then `node scripts/sync-from-wellfriend.mjs <checkout>`,
typecheck, build and test. Engine pins (`shared/editor-engine-pin.json`, `shared/wellfriendpdf-sdk-pin.json`) are copies of the
monorepo's and are refreshed by the same sync.
