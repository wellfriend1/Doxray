-- Wellfriend OCR: saved Extract templates (docs/ocr/architecture.md §9.4) and
-- the per-person page dedupe hash (§5.2). Additive and idempotent, OCR tables
-- only, no foreign key out of OCR (§2.4.2), like `*_ocr_engine`.

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrTemplate" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "schema" JSONB,
    "queries" TEXT[] DEFAULT ARRAY[]::TEXT[],
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrTemplate_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrTemplate_userId_name_key" ON "OcrTemplate"("userId", "name");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrTemplate_userId_createdAt_idx" ON "OcrTemplate"("userId", "createdAt");

-- A template holds a schema or questions, never neither.
ALTER TABLE "OcrTemplate" DROP CONSTRAINT IF EXISTS "OcrTemplate_content_check";
ALTER TABLE "OcrTemplate" ADD CONSTRAINT "OcrTemplate_content_check"
  CHECK ("schema" IS NOT NULL OR cardinality("queries") > 0);

-- AlterTable
ALTER TABLE "OcrPage" ADD COLUMN IF NOT EXISTS "dedupeHash" TEXT;

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPage_userId_dedupeHash_idx" ON "OcrPage"("userId", "dedupeHash");
