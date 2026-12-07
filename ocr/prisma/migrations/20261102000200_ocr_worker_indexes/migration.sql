-- OCR worker review: indexes for the queue's lease and the sweepers' scans.
-- The partial and expression indexes cannot be expressed in Prisma; the
-- models in prisma/models/ocr.prisma say so next to them.

-- The lease's candidates (wf_ocr::queue::candidates): each person's queued
-- tasks by page start, priority and due time, read a few at a time instead
-- of ranking the whole queue.
CREATE INDEX IF NOT EXISTS "OcrPageTask_queued_lease_idx" ON "OcrPageTask"
  ("userId", ((stage = 'page' AND "firstLeasedAt" IS NULL)), priority, "availableAt", "pageNo", id)
  WHERE status = 'queued';

-- The 24-hour input retention (wf_ocr::sweepers::retention): jobs whose
-- inputs are still kept, by their expiry (a full scan of every job each sweep
-- without it).
CREATE INDEX IF NOT EXISTS "OcrJob_inputExpiresAt_kept_idx" ON "OcrJob" ("inputExpiresAt")
  WHERE "inputKey" IS NOT NULL;

-- The 13-month metadata purge (wf_ocr::erasure::purge_job_metadata): jobs by
-- creation time.
CREATE INDEX IF NOT EXISTS "OcrJob_createdAt_idx" ON "OcrJob"("createdAt");

-- The refunds of a commit (wf_ocr::lifecycle::refund_job_tx, the ledger
-- reconciliation): entries that reverse another, by the entry they reverse.
CREATE INDEX IF NOT EXISTS "OcrLedgerEntry_reversesId_idx" ON "OcrLedgerEntry" ("reversesId")
  WHERE "reversesId" IS NOT NULL;
