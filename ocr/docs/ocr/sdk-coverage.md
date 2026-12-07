# OCR in the SDKs and the browser client

| Surface | What covers OCR | Gap and plan |
|---|---|---|
| `/api/ocr/v1` (the dedicated OCR API) | `sdk/contracts/ocr-v1.openapi.json` (OpenAPI 3.1, 21 paths, kept equal to the crate's `ROUTES` by `scripts/ocr-pages-contract-tests.mjs`) and `docs/ocr/api-auth-matrix.md` | The language SDKs (`sdk/typescript`, `sdk/python`, `sdk/go`, `sdk/rust`, `sdk/cli`) are generated from `sdk/contracts/platform-v2.generated.json` only, so they have no OCR-specific methods yet. Generate them from the OCR OpenAPI file with the same generator when the SDKs are next released; until then use the OpenAPI file with any client generator. |
| `/api/v2/document-operations` | the tool id `ocr-pdf` (`documents.process`), run by the OCR service through `wf-platform-server::ocr_operation` | Covered by the existing v2 contract and SDKs. |
| Website tool route | `POST /api/tools/ocr-pdf/jobs` (`wf-ocr::website`) | Same OCR service; not a public API. |
| Browser client | `src/lib/ocr/api.ts` (every call is checked against `ROUTES` and the edge route table) | The dashboard does not call `detect`, `webhooks` or the billing routes; those are API-only or withdrawn. |
