-- Wellfriend OCR operations (docs/ocr/architecture.md §7.1, §17.4): the
-- worker reports which `OcrModelRoute` revision it runs (or why it fell back
-- to its built-in routes), and the check-pass paging alert remembers which
-- model it paged for in which window, so it pages once per model per window.
-- Additive and idempotent, OCR tables only, no foreign key out of OCR
-- (§2.4.2), like `*_ocr_engine`.

-- ---------------------------------------------------------------------------
-- Route status (§7.1): the revision of the route table each worker runs
-- (`builtin` when it runs its built-in routes) and, when it did not take
-- the stored table, why.

ALTER TABLE "OcrEngineStatus" ADD COLUMN IF NOT EXISTS "routesRevision" TEXT;
ALTER TABLE "OcrEngineStatus" ADD COLUMN IF NOT EXISTS "routesNote" TEXT;

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrModelRoute_active_createdAt_idx" ON "OcrModelRoute"("active", "createdAt");

-- ---------------------------------------------------------------------------
-- Quality alerts (§17.4: "A 2-point drop in check-pass rate pages the
-- owner"): one row per model and alert window.

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrQualityAlert" (
    "id" TEXT NOT NULL,
    "modelKey" TEXT NOT NULL,
    "windowStart" TIMESTAMP(3) NOT NULL,
    "checkPassRate" DOUBLE PRECISION NOT NULL,
    "baselineRate" DOUBLE PRECISION NOT NULL,
    "documents" INTEGER NOT NULL,
    "baselineDocuments" INTEGER NOT NULL,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT "OcrQualityAlert_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrQualityAlert_modelKey_windowStart_key" ON "OcrQualityAlert"("modelKey", "windowStart");
CREATE INDEX IF NOT EXISTS "OcrQualityAlert_createdAt_idx" ON "OcrQualityAlert"("createdAt");
