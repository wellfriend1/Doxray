# Source of truth

The source of this package is the **`editor` component of the wellfriend monorepo** (`components/editor/paths.txt`, plus the UI kit and helper
modules listed in `mirror-manifest.txt`). The monorepo stays the source of everything; this directory is a mirror with the same file layout
under `src/`, `shared/` and `scripts/`, and the only hand-written files are:

- `src/index.ts`, `src/env.d.ts`, `src/shims/*`, `src/styles/package.css`
- `scripts/aliases.mjs`, `scripts/build.mjs`, `scripts/build-css.mjs`, `scripts/test.mjs`, `scripts/sync-from-wellfriend.mjs`, `test/*`, `demo/*`,
  `types/index.d.ts`, `package.json`, `tsconfig.json`, the docs

Mirrored from outside `src/`: `scripts/pdf-studio-interaction-tests.ts` and `scripts/stage-editor-engine.mjs` (the monorepo's own files,
unchanged), `shared/plan-features.json`, `shared/pricing/credit-prices.json` and the two engine pins.

Change the editor in the monorepo and refresh the mirror:

```
node scripts/sync-from-wellfriend.mjs /path/to/wellfriend      # copies every file in mirror-manifest.txt, then reports what changed
pnpm typecheck && pnpm build && WELLFRIEND_CHECKOUT=/path/to/wellfriend pnpm test
```

A new file in `pdf-studio/` must be added to `mirror-manifest.txt` (the boundary test fails on an unlisted file under `src/`). The website's
`pdf-studio/host-next.tsx` is deliberately not mirrored: it is the Next.js host and imports `next/*`.

Changes made here to a mirrored file must be carried back to the monorepo (`scripts/components/wf-components.py sync-up editor <this repo>` for the
editor component's own files; the UI kit and helpers belong to other components there) or the next refresh overwrites them.
No GitHub CI/CD: build and test on the VM.

Engine pin: `shared/editor-engine-pin.json` and `shared/wellfriendpdf-sdk-pin.json` are copies of the monorepo's files of the same name and must stay equal to them.

## Follow-ups for the monorepo (not done here; the monorepo's source is not edited from this repository)

1. `components/editor/paths.txt` does not list `scripts/pdf-studio-interaction-tests.ts`; this package mirrors and runs it, so the component
   should own it.
2. `docs/editor/README-sdk.md` still says the package is "not built yet" and describes an alias layout (`src/studio`, `src/ui-kit`,
   `src/host-lib`) the package does not use: the package keeps the monorepo layout (`@/*` to `src/*`) plus five shims. Point it at this
   package's `README.md`.
3. `docs/editor/sdk-boundary.md` says every API call goes through `host.request`. Some still call `fetch` with same-origin paths:
   `pdf-studio-editor.tsx` (document metadata, `pdf-index`, content), `pdf-studio-drafts.ts`, `pdf-font-library.ts` (stored fonts, catalogs),
   `pdf-studio-prefill-panel.tsx` (snippets), `pdf-studio-ocr-read.ts` (AI-processing consent), `src/lib/ocr/api.ts`. Routing them through
   `studioRequest` (as the signing, share and save calls already are) removes the same-origin limit documented in `README.md`.
4. The signing adapters (`components/dashboard/signature-*-adapter.ts`, `components/signatures/signature-recipient-adapter.ts`) import
   `@/lib/browser-request`; the package shims that to `host.request`. Importing `studioRequest` there directly would make the shim unnecessary.
5. For the website to consume this package instead of its own copy later: depend on `@wellfriendpdf/editor`, keep `host-next.tsx` as the
   website's `StudioHost` (pass `next/link`, the App Router and the app transport), import `@wellfriendpdf/editor/styles.css` only where the
   website's own Tailwind build does not already cover the editor, and stage the engine with the package's `stage-engine` export.
