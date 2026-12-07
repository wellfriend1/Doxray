-- Wellfriend OCR's monthly browser allowance (docs/ocr/architecture.md §3.8,
-- `wf_ocr::allowance`): 100 free runs per person per UTC month on the browser
-- channel, a run being free when it has at most 15 pages. One row per free
-- run, keyed by its job; a failed or canceled run is returned once. Additive
-- and idempotent, OCR tables only, no foreign key out of OCR (§2.4.2), like
-- `*_ocr_engine`. The one-time free grant's buckets are not touched.

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrMonthlyFreeRun" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "month" TEXT NOT NULL,
    "jobId" TEXT NOT NULL,
    "pages" INTEGER NOT NULL,
    "returnedAt" TIMESTAMP(3),
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT "OcrMonthlyFreeRun_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrMonthlyFreeRun_jobId_key" ON "OcrMonthlyFreeRun"("jobId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrMonthlyFreeRun_userId_month_idx" ON "OcrMonthlyFreeRun"("userId", "month");

-- A run is free only up to 15 pages (`wf_ocr::allowance::FREE_RUN_MAX_PAGES`);
-- the month is `YYYY-MM`.
ALTER TABLE "OcrMonthlyFreeRun" DROP CONSTRAINT IF EXISTS "OcrMonthlyFreeRun_values_check";
ALTER TABLE "OcrMonthlyFreeRun" ADD CONSTRAINT "OcrMonthlyFreeRun_values_check"
  CHECK ("pages" BETWEEN 1 AND 15 AND "month" ~ '^[0-9]{4}-(0[1-9]|1[0-2])$');
