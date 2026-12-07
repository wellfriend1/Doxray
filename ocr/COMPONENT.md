# Wellfriend OCR

The OCR system: the Rust engine workspace (intake, raster, vision, models, pipeline, store, worker, CLI), the /api/ocr/v1 API crate, the dashboard, public tool and Admin pages, the OCR database models and migrations, contracts and tests.

This repository is a component of the Wellfriend monorepo and keeps the **same file layout** as the main repository.
The main `wellfriend` repository stays the source of everything; changes move in both directions with
`scripts/components/wf-components.py` (`sync-down` main to here, `sync-up` here to main) on the VM.

## Owned paths

- `services/wellfriend-ocr-rs/`
- `services/wellfriend-core-rs/crates/wf-ocr/`
- `src/components/dashboard/ocr/`
- `src/components/ocr-admin/`
- `src/lib/ocr/`
- `src/app/dashboard/ocr/`
- `src/app/tools/ocr/`
- `src/app/admin/operations/ocr/`
- `shared/contracts/ocr/`
- `docs/ocr/`
- `scripts/install-ocr-worker.sh`
- `scripts/ocr-pages-contract-tests.mjs`
- `scripts/ocr-provider-cleanup-tests.mjs`
- `prisma/models/ocr.prisma`
- `prisma/migrations/*ocr*`
- `public/fonts/pdf-edit/`
- `public/fonts/font-list.json`

## Using it in another website

Services: wellfriend-ocr-worker (needs OCR_* environment files and the provider key files named in docs/ocr) and the `wf-ocr` crate inside a wellfriend-core-rs workspace. Database: apply prisma/models/ocr.prisma and its migrations; the models reference User and Organisation by id, so provide those two tables (or compatible views). Models and routes are configured in the Admin pages, not in code.
