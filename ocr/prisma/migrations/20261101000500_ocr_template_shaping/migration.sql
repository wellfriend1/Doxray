-- Wellfriend OCR template output shaping (docs/ocr/architecture.md §9.5):
-- a template's columns, grain, date style, separators, currency and
-- metadata choice for the XLSX and CSV outputs, checked by
-- `wf_ocr::schema::check_shaping` and stored with its defaults written
-- out. Its own column because templates built from questions or from a
-- plain-English description have no schema to hold it. Additive and
-- idempotent, OCR tables only, no foreign key out of OCR (§2.4.2), like
-- `*_ocr_engine`.

ALTER TABLE "OcrTemplate" ADD COLUMN IF NOT EXISTS "shaping" JSONB;
