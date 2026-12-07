-- Wellfriend OCR for guests (docs/ocr/architecture.md §3.9): a visitor who is
-- not signed in (the Studio guest, wf_foundation::studio_guest) gets 100 free
-- runs per UTC month, each free up to 15 pages, counted per guest and per
-- network (an HMAC key of the client address; the address is never stored).
-- A guest job is owned by the internal guest owner and carries its guest id
-- and network key, read at intake. Additive and idempotent, OCR tables only,
-- no foreign key out of OCR (§2.4.2), like `*_ocr_monthly_free_runs`.

-- AlterTable
ALTER TABLE "OcrJob" ADD COLUMN IF NOT EXISTS "guestId" TEXT,
ADD COLUMN IF NOT EXISTS "guestNetworkKey" TEXT;

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrJob_guestId_createdAt_idx" ON "OcrJob"("guestId", "createdAt");

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrGuestFreeRun" (
    "id" TEXT NOT NULL,
    "guestId" TEXT NOT NULL,
    "networkKey" TEXT NOT NULL,
    "month" TEXT NOT NULL,
    "jobId" TEXT NOT NULL,
    "pages" INTEGER NOT NULL,
    "returnedAt" TIMESTAMP(3),
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT "OcrGuestFreeRun_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrGuestFreeRun_jobId_key" ON "OcrGuestFreeRun"("jobId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrGuestFreeRun_guestId_month_idx" ON "OcrGuestFreeRun"("guestId", "month");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrGuestFreeRun_networkKey_month_idx" ON "OcrGuestFreeRun"("networkKey", "month");

-- A run is free only up to 15 pages; the month is `YYYY-MM`; the network
-- key is an HMAC-SHA256 in hex.
ALTER TABLE "OcrGuestFreeRun" DROP CONSTRAINT IF EXISTS "OcrGuestFreeRun_values_check";
ALTER TABLE "OcrGuestFreeRun" ADD CONSTRAINT "OcrGuestFreeRun_values_check"
  CHECK ("pages" BETWEEN 1 AND 15 AND "month" ~ '^[0-9]{4}-(0[1-9]|1[0-2])$' AND "networkKey" ~ '^[0-9a-f]{64}$');
