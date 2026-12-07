-- Wellfriend OCR live monitoring (docs/ocr/architecture.md §7.1, §15.4,
-- §17.4): one internal row per model call, which the private Admin
-- dashboard reads per model and per document type, and each worker's engine
-- status, which `GET /api/ocr/v1/health` turns into its `degraded` flag.
-- Additive and idempotent, OCR tables only, no foreign key out of OCR
-- (§2.4.2), like `*_ocr_engine`.

-- ---------------------------------------------------------------------------
-- Model calls (§7.1 "All attempts are logged", §17.4). Internal only: model
-- keys never reach a user. The extract call of each extracted document also
-- carries that document's outcome (checks passed, repaired, confidence and
-- its page count), so check-pass, repair and confidence are read per model
-- and per document type from the same rows.

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrModelCall" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "jobId" TEXT,
    "pageNo" INTEGER,
    "role" TEXT NOT NULL,
    "modelKey" TEXT NOT NULL,
    "escalation" INTEGER NOT NULL DEFAULT 0,
    "outcome" TEXT NOT NULL,
    "attempts" INTEGER NOT NULL DEFAULT 1,
    "cached" BOOLEAN NOT NULL DEFAULT false,
    "inputTokens" INTEGER NOT NULL DEFAULT 0,
    "outputTokens" INTEGER NOT NULL DEFAULT 0,
    "cachedTokens" INTEGER NOT NULL DEFAULT 0,
    "costMicroUsd" BIGINT NOT NULL DEFAULT 0,
    "latencyMs" INTEGER NOT NULL DEFAULT 0,
    "docType" TEXT,
    "documentNo" INTEGER,
    "documentPages" INTEGER,
    "checksPassed" BOOLEAN,
    "repaired" BOOLEAN,
    "confidence" DOUBLE PRECISION,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT "OcrModelCall_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrModelCall_createdAt_idx" ON "OcrModelCall"("createdAt");
CREATE INDEX IF NOT EXISTS "OcrModelCall_modelKey_createdAt_idx" ON "OcrModelCall"("modelKey", "createdAt");
CREATE INDEX IF NOT EXISTS "OcrModelCall_jobId_idx" ON "OcrModelCall"("jobId");

ALTER TABLE "OcrModelCall" DROP CONSTRAINT IF EXISTS "OcrModelCall_values_check";
ALTER TABLE "OcrModelCall" ADD CONSTRAINT "OcrModelCall_values_check"
  CHECK ("escalation" >= 0 AND "attempts" >= 0 AND "costMicroUsd" >= 0 AND "latencyMs" >= 0
         AND "inputTokens" >= 0 AND "outputTokens" >= 0 AND "cachedTokens" >= 0
         AND ("confidence" IS NULL OR ("confidence" >= 0 AND "confidence" <= 1)));

-- ---------------------------------------------------------------------------
-- Engine status (§15.4): each worker reports whether its engine is degraded
-- (a model's circuit breaker open, or leasing paused after a provider
-- outage). A report older than the health read's freshness window is
-- ignored, so a stopped worker never leaves the banner up.

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrEngineStatus" (
    "workerId" TEXT NOT NULL,
    "degraded" BOOLEAN NOT NULL DEFAULT false,
    "openCircuits" INTEGER NOT NULL DEFAULT 0,
    "paused" BOOLEAN NOT NULL DEFAULT false,
    "reportedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrEngineStatus_pkey" PRIMARY KEY ("workerId")
);

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrEngineStatus_reportedAt_idx" ON "OcrEngineStatus"("reportedAt");
