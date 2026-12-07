-- Wellfriend OCR (docs/ocr/architecture.md §18, docs/ocr/rust-engine-plan.md
-- §3.3): every table of prisma/models/ocr.prisma, in its own migration.
-- Additive and idempotent. No foreign key leaves the OCR tables: the only
-- outside reference is the plain "userId" column (architecture §2.4.2), so
-- the whole set can be dropped without touching any other table.

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrPageAccount" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "overflow" BOOLEAN NOT NULL DEFAULT true,
    "restricted" BOOLEAN NOT NULL DEFAULT false,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrPageAccount_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrFreeGrant" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "emailHash" TEXT NOT NULL,
    "apiPages" INTEGER NOT NULL,
    "browserPages" INTEGER NOT NULL,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT "OcrFreeGrant_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrPageBucket" (
    "id" TEXT NOT NULL,
    "accountId" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "channel" TEXT NOT NULL,
    "source" TEXT NOT NULL,
    "sourceRef" TEXT NOT NULL,
    "pagesTotal" INTEGER NOT NULL DEFAULT 0,
    "pagesUsed" INTEGER NOT NULL DEFAULT 0,
    "pagesReserved" INTEGER NOT NULL DEFAULT 0,
    "expiresAt" TIMESTAMP(3),
    "expiredAt" TIMESTAMP(3),
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrPageBucket_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrLedgerEntry" (
    "id" TEXT NOT NULL,
    "accountId" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "bucketId" TEXT NOT NULL,
    "type" TEXT NOT NULL,
    "pages" INTEGER NOT NULL,
    "reservationId" TEXT,
    "jobId" TEXT,
    "pageNo" INTEGER,
    "reversesId" TEXT,
    "reason" TEXT,
    "idempotencyKey" TEXT NOT NULL,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT "OcrLedgerEntry_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrReservation" (
    "id" TEXT NOT NULL,
    "accountId" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "jobId" TEXT NOT NULL,
    "channel" TEXT NOT NULL,
    "pages" INTEGER NOT NULL,
    "pagesCommitted" INTEGER NOT NULL DEFAULT 0,
    "pagesReleased" INTEGER NOT NULL DEFAULT 0,
    "split" JSONB NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'OPEN',
    "expiresAt" TIMESTAMP(3) NOT NULL,
    "closedAt" TIMESTAMP(3),
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrReservation_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrApiKey" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "mode" TEXT NOT NULL,
    "prefix" TEXT NOT NULL,
    "keyHmac" TEXT NOT NULL,
    "last4" TEXT NOT NULL,
    "scopes" TEXT[] DEFAULT ARRAY[]::TEXT[],
    "lastUsedAt" TIMESTAMP(3),
    "revokedAt" TIMESTAMP(3),
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrApiKey_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrIdempotencyKey" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "key" TEXT NOT NULL,
    "scope" TEXT NOT NULL,
    "requestHash" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'pending',
    "responseStatus" INTEGER,
    "responseBody" JSONB,
    "resourceId" TEXT,
    "expiresAt" TIMESTAMP(3) NOT NULL,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrIdempotencyKey_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrJob" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "apiKeyId" TEXT,
    "channel" TEXT NOT NULL,
    "mode" TEXT NOT NULL,
    "engine" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'queued',
    "testMode" BOOLEAN NOT NULL DEFAULT false,
    "quality" TEXT NOT NULL DEFAULT 'standard',
    "options" JSONB NOT NULL,
    "inputKey" TEXT,
    "inputName" TEXT,
    "inputMediaType" TEXT,
    "inputBytes" INTEGER NOT NULL DEFAULT 0,
    "inputSha256" TEXT,
    "pageCount" INTEGER,
    "pagesDone" INTEGER NOT NULL DEFAULT 0,
    "pagesFailed" INTEGER NOT NULL DEFAULT 0,
    "pagesCharged" INTEGER NOT NULL DEFAULT 0,
    "pagesFree" INTEGER NOT NULL DEFAULT 0,
    "errorCode" TEXT,
    "idempotencyKey" TEXT,
    "webhookUrl" TEXT,
    "resultKey" TEXT,
    "inputExpiresAt" TIMESTAMP(3) NOT NULL,
    "retentionExpiresAt" TIMESTAMP(3) NOT NULL,
    "contentDeletedAt" TIMESTAMP(3),
    "startedAt" TIMESTAMP(3),
    "completedAt" TIMESTAMP(3),
    "canceledAt" TIMESTAMP(3),
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrJob_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrPage" (
    "id" TEXT NOT NULL,
    "jobId" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "pageNo" INTEGER NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'pending',
    "kind" TEXT,
    "charged" BOOLEAN NOT NULL DEFAULT false,
    "errorCode" TEXT,
    "resultKey" TEXT,
    "checkpointHash" TEXT,
    "imageSha256" TEXT,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrPage_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrPageTask" (
    "id" TEXT NOT NULL,
    "jobId" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "pageNo" INTEGER NOT NULL DEFAULT 0,
    "stage" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'queued',
    "attempts" INTEGER NOT NULL DEFAULT 0,
    "maxAttempts" INTEGER NOT NULL DEFAULT 5,
    "priority" INTEGER NOT NULL DEFAULT 0,
    "leaseOwner" TEXT,
    "leaseExpiresAt" TIMESTAMP(3),
    "heartbeatAt" TIMESTAMP(3),
    "availableAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "payload" JSONB NOT NULL DEFAULT '{}',
    "lastErrorCode" TEXT,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrPageTask_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrStageCheckpoint" (
    "id" TEXT NOT NULL,
    "jobId" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "pageNo" INTEGER NOT NULL,
    "stage" TEXT NOT NULL,
    "inputHash" TEXT NOT NULL,
    "outputKey" TEXT NOT NULL,
    "outputSha256" TEXT,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT "OcrStageCheckpoint_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrModelRoute" (
    "id" TEXT NOT NULL,
    "role" TEXT NOT NULL,
    "tier" TEXT NOT NULL,
    "userId" TEXT,
    "chain" JSONB NOT NULL,
    "active" BOOLEAN NOT NULL DEFAULT true,
    "updatedBy" TEXT NOT NULL,
    "reason" TEXT,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrModelRoute_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrPromptVersion" (
    "id" TEXT NOT NULL,
    "role" TEXT NOT NULL,
    "version" INTEGER NOT NULL,
    "text" TEXT NOT NULL,
    "sha256" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'draft',
    "evalRunId" TEXT,
    "createdBy" TEXT NOT NULL,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrPromptVersion_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrWebhookEndpoint" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "url" TEXT NOT NULL,
    "events" TEXT[] DEFAULT ARRAY[]::TEXT[],
    "status" TEXT NOT NULL DEFAULT 'active',
    "secretCiphertext" BYTEA NOT NULL,
    "secretEncryption" JSONB NOT NULL,
    "secretWrappedKey" TEXT NOT NULL,
    "secretSha256" TEXT NOT NULL,
    "secretLast4" TEXT NOT NULL,
    "consecutiveFailures" INTEGER NOT NULL DEFAULT 0,
    "lastSuccessAt" TIMESTAMP(3),
    "lastFailureAt" TIMESTAMP(3),
    "deletedAt" TIMESTAMP(3),
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrWebhookEndpoint_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrWebhookDelivery" (
    "id" TEXT NOT NULL,
    "endpointId" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "jobId" TEXT,
    "event" TEXT NOT NULL,
    "dedupeKey" TEXT NOT NULL,
    "payload" JSONB NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'pending',
    "attempts" INTEGER NOT NULL DEFAULT 0,
    "nextAttemptAt" TIMESTAMP(3) NOT NULL,
    "lastStatusCode" INTEGER,
    "lastError" TEXT,
    "deliveredAt" TIMESTAMP(3),
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrWebhookDelivery_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrPageAccount_userId_key" ON "OcrPageAccount"("userId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrFreeGrant_userId_key" ON "OcrFreeGrant"("userId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrFreeGrant_emailHash_key" ON "OcrFreeGrant"("emailHash");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPageBucket_userId_channel_expiresAt_idx" ON "OcrPageBucket"("userId", "channel", "expiresAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPageBucket_expiresAt_expiredAt_idx" ON "OcrPageBucket"("expiresAt", "expiredAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrPageBucket_accountId_source_sourceRef_key" ON "OcrPageBucket"("accountId", "source", "sourceRef");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrLedgerEntry_idempotencyKey_key" ON "OcrLedgerEntry"("idempotencyKey");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrLedgerEntry_accountId_createdAt_idx" ON "OcrLedgerEntry"("accountId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrLedgerEntry_bucketId_type_idx" ON "OcrLedgerEntry"("bucketId", "type");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrLedgerEntry_reservationId_bucketId_idx" ON "OcrLedgerEntry"("reservationId", "bucketId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrLedgerEntry_jobId_idx" ON "OcrLedgerEntry"("jobId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrReservation_jobId_key" ON "OcrReservation"("jobId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrReservation_status_expiresAt_idx" ON "OcrReservation"("status", "expiresAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrReservation_userId_status_idx" ON "OcrReservation"("userId", "status");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrApiKey_keyHmac_key" ON "OcrApiKey"("keyHmac");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrApiKey_userId_createdAt_idx" ON "OcrApiKey"("userId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrIdempotencyKey_expiresAt_idx" ON "OcrIdempotencyKey"("expiresAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrIdempotencyKey_userId_key_key" ON "OcrIdempotencyKey"("userId", "key");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrJob_userId_createdAt_idx" ON "OcrJob"("userId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrJob_status_updatedAt_idx" ON "OcrJob"("status", "updatedAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrJob_retentionExpiresAt_contentDeletedAt_idx" ON "OcrJob"("retentionExpiresAt", "contentDeletedAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrJob_userId_idempotencyKey_idx" ON "OcrJob"("userId", "idempotencyKey");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPage_userId_imageSha256_idx" ON "OcrPage"("userId", "imageSha256");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrPage_jobId_pageNo_key" ON "OcrPage"("jobId", "pageNo");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPageTask_status_availableAt_priority_idx" ON "OcrPageTask"("status", "availableAt", "priority");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPageTask_status_leaseExpiresAt_idx" ON "OcrPageTask"("status", "leaseExpiresAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrPageTask_jobId_stage_pageNo_key" ON "OcrPageTask"("jobId", "stage", "pageNo");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrStageCheckpoint_jobId_pageNo_stage_inputHash_key" ON "OcrStageCheckpoint"("jobId", "pageNo", "stage", "inputHash");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrModelRoute_role_tier_active_idx" ON "OcrModelRoute"("role", "tier", "active");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrModelRoute_userId_idx" ON "OcrModelRoute"("userId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrPromptVersion_role_version_key" ON "OcrPromptVersion"("role", "version");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrWebhookEndpoint_userId_createdAt_idx" ON "OcrWebhookEndpoint"("userId", "createdAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrWebhookDelivery_dedupeKey_key" ON "OcrWebhookDelivery"("dedupeKey");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrWebhookDelivery_status_nextAttemptAt_idx" ON "OcrWebhookDelivery"("status", "nextAttemptAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrWebhookDelivery_userId_createdAt_idx" ON "OcrWebhookDelivery"("userId", "createdAt");

-- AddForeignKey
ALTER TABLE "OcrPageBucket" DROP CONSTRAINT IF EXISTS "OcrPageBucket_accountId_fkey";
ALTER TABLE "OcrPageBucket" ADD CONSTRAINT "OcrPageBucket_accountId_fkey" FOREIGN KEY ("accountId") REFERENCES "OcrPageAccount"("id") ON DELETE RESTRICT ON UPDATE CASCADE;

-- AddForeignKey
ALTER TABLE "OcrLedgerEntry" DROP CONSTRAINT IF EXISTS "OcrLedgerEntry_accountId_fkey";
ALTER TABLE "OcrLedgerEntry" ADD CONSTRAINT "OcrLedgerEntry_accountId_fkey" FOREIGN KEY ("accountId") REFERENCES "OcrPageAccount"("id") ON DELETE RESTRICT ON UPDATE CASCADE;

-- AddForeignKey
ALTER TABLE "OcrLedgerEntry" DROP CONSTRAINT IF EXISTS "OcrLedgerEntry_bucketId_fkey";
ALTER TABLE "OcrLedgerEntry" ADD CONSTRAINT "OcrLedgerEntry_bucketId_fkey" FOREIGN KEY ("bucketId") REFERENCES "OcrPageBucket"("id") ON DELETE RESTRICT ON UPDATE CASCADE;

-- AddForeignKey
ALTER TABLE "OcrLedgerEntry" DROP CONSTRAINT IF EXISTS "OcrLedgerEntry_reservationId_fkey";
ALTER TABLE "OcrLedgerEntry" ADD CONSTRAINT "OcrLedgerEntry_reservationId_fkey" FOREIGN KEY ("reservationId") REFERENCES "OcrReservation"("id") ON DELETE RESTRICT ON UPDATE CASCADE;

-- AddForeignKey
ALTER TABLE "OcrReservation" DROP CONSTRAINT IF EXISTS "OcrReservation_accountId_fkey";
ALTER TABLE "OcrReservation" ADD CONSTRAINT "OcrReservation_accountId_fkey" FOREIGN KEY ("accountId") REFERENCES "OcrPageAccount"("id") ON DELETE RESTRICT ON UPDATE CASCADE;

-- AddForeignKey
ALTER TABLE "OcrPage" DROP CONSTRAINT IF EXISTS "OcrPage_jobId_fkey";
ALTER TABLE "OcrPage" ADD CONSTRAINT "OcrPage_jobId_fkey" FOREIGN KEY ("jobId") REFERENCES "OcrJob"("id") ON DELETE CASCADE ON UPDATE CASCADE;

-- AddForeignKey
ALTER TABLE "OcrPageTask" DROP CONSTRAINT IF EXISTS "OcrPageTask_jobId_fkey";
ALTER TABLE "OcrPageTask" ADD CONSTRAINT "OcrPageTask_jobId_fkey" FOREIGN KEY ("jobId") REFERENCES "OcrJob"("id") ON DELETE CASCADE ON UPDATE CASCADE;

-- AddForeignKey
ALTER TABLE "OcrStageCheckpoint" DROP CONSTRAINT IF EXISTS "OcrStageCheckpoint_jobId_fkey";
ALTER TABLE "OcrStageCheckpoint" ADD CONSTRAINT "OcrStageCheckpoint_jobId_fkey" FOREIGN KEY ("jobId") REFERENCES "OcrJob"("id") ON DELETE CASCADE ON UPDATE CASCADE;

-- AddForeignKey
ALTER TABLE "OcrWebhookDelivery" DROP CONSTRAINT IF EXISTS "OcrWebhookDelivery_endpointId_fkey";
ALTER TABLE "OcrWebhookDelivery" ADD CONSTRAINT "OcrWebhookDelivery_endpointId_fkey" FOREIGN KEY ("endpointId") REFERENCES "OcrWebhookEndpoint"("id") ON DELETE CASCADE ON UPDATE CASCADE;


-- ---------------------------------------------------------------------------
-- Value sets and the page-balance invariants, enforced by the database as well
-- as by wf-ocr (crates/wf-ocr/src/ledger.rs).

ALTER TABLE "OcrPageBucket" DROP CONSTRAINT IF EXISTS "OcrPageBucket_channel_check";
ALTER TABLE "OcrPageBucket" ADD CONSTRAINT "OcrPageBucket_channel_check" CHECK ("channel" IN ('api','browser','both'));
ALTER TABLE "OcrPageBucket" DROP CONSTRAINT IF EXISTS "OcrPageBucket_source_check";
ALTER TABLE "OcrPageBucket" ADD CONSTRAINT "OcrPageBucket_source_check"
  CHECK ("source" IN ('free_api','free_browser','plan','topup','topup_bonus','adjustment'));
-- pages_used <= pages_total, and reserved pages are never more than the rest.
ALTER TABLE "OcrPageBucket" DROP CONSTRAINT IF EXISTS "OcrPageBucket_pages_check";
ALTER TABLE "OcrPageBucket" ADD CONSTRAINT "OcrPageBucket_pages_check"
  CHECK ("pagesTotal" >= 0 AND "pagesUsed" >= 0 AND "pagesReserved" >= 0 AND "pagesUsed" + "pagesReserved" <= "pagesTotal");

ALTER TABLE "OcrLedgerEntry" DROP CONSTRAINT IF EXISTS "OcrLedgerEntry_type_check";
ALTER TABLE "OcrLedgerEntry" ADD CONSTRAINT "OcrLedgerEntry_type_check"
  CHECK ("type" IN ('GRANT','RESERVE','COMMIT','RELEASE','TOPUP','TOPUP_BONUS','REFUND','EXPIRE','ADJUST'));
ALTER TABLE "OcrLedgerEntry" DROP CONSTRAINT IF EXISTS "OcrLedgerEntry_pages_check";
ALTER TABLE "OcrLedgerEntry" ADD CONSTRAINT "OcrLedgerEntry_pages_check" CHECK (
  ("type" IN ('GRANT','TOPUP','TOPUP_BONUS','RESERVE','COMMIT','RELEASE','REFUND') AND "pages" > 0)
  OR ("type" = 'EXPIRE' AND "pages" < 0)
  OR ("type" = 'ADJUST' AND "pages" <> 0));
ALTER TABLE "OcrLedgerEntry" DROP CONSTRAINT IF EXISTS "OcrLedgerEntry_reservation_check";
ALTER TABLE "OcrLedgerEntry" ADD CONSTRAINT "OcrLedgerEntry_reservation_check"
  CHECK ("type" NOT IN ('RESERVE','COMMIT','RELEASE') OR "reservationId" IS NOT NULL);

ALTER TABLE "OcrReservation" DROP CONSTRAINT IF EXISTS "OcrReservation_status_check";
ALTER TABLE "OcrReservation" ADD CONSTRAINT "OcrReservation_status_check" CHECK ("status" IN ('OPEN','CLOSED'));
ALTER TABLE "OcrReservation" DROP CONSTRAINT IF EXISTS "OcrReservation_pages_check";
ALTER TABLE "OcrReservation" ADD CONSTRAINT "OcrReservation_pages_check"
  CHECK ("pages" > 0 AND "pagesCommitted" >= 0 AND "pagesReleased" >= 0 AND "pagesCommitted" + "pagesReleased" <= "pages");

ALTER TABLE "OcrApiKey" DROP CONSTRAINT IF EXISTS "OcrApiKey_mode_check";
ALTER TABLE "OcrApiKey" ADD CONSTRAINT "OcrApiKey_mode_check"
  CHECK (("mode" = 'live' AND "prefix" = 'ocr_live_') OR ("mode" = 'test' AND "prefix" = 'ocr_test_'));

ALTER TABLE "OcrIdempotencyKey" DROP CONSTRAINT IF EXISTS "OcrIdempotencyKey_status_check";
ALTER TABLE "OcrIdempotencyKey" ADD CONSTRAINT "OcrIdempotencyKey_status_check" CHECK ("status" IN ('pending','completed'));

ALTER TABLE "OcrJob" DROP CONSTRAINT IF EXISTS "OcrJob_status_check";
ALTER TABLE "OcrJob" ADD CONSTRAINT "OcrJob_status_check"
  CHECK ("status" IN ('queued','running','completed','partially_completed','failed','canceled'));
ALTER TABLE "OcrJob" DROP CONSTRAINT IF EXISTS "OcrJob_kind_check";
ALTER TABLE "OcrJob" ADD CONSTRAINT "OcrJob_kind_check"
  CHECK ("channel" IN ('api','browser') AND "mode" IN ('read','extract') AND "engine" IN ('read-v1','extract-v1')
         AND "quality" IN ('fast','standard','high'));
ALTER TABLE "OcrJob" DROP CONSTRAINT IF EXISTS "OcrJob_pages_check";
ALTER TABLE "OcrJob" ADD CONSTRAINT "OcrJob_pages_check"
  CHECK ("pagesDone" >= 0 AND "pagesFailed" >= 0 AND "pagesCharged" >= 0 AND "pagesFree" >= 0 AND ("pageCount" IS NULL OR "pageCount" >= 0));

ALTER TABLE "OcrPage" DROP CONSTRAINT IF EXISTS "OcrPage_status_check";
ALTER TABLE "OcrPage" ADD CONSTRAINT "OcrPage_status_check"
  CHECK ("status" IN ('pending','running','succeeded','failed','blank','duplicate','canceled') AND "pageNo" >= 1);

ALTER TABLE "OcrPageTask" DROP CONSTRAINT IF EXISTS "OcrPageTask_status_check";
ALTER TABLE "OcrPageTask" ADD CONSTRAINT "OcrPageTask_status_check"
  CHECK ("status" IN ('queued','leased','succeeded','failed','canceled') AND "stage" IN ('intake','page','finalize') AND "pageNo" >= 0);

ALTER TABLE "OcrWebhookEndpoint" DROP CONSTRAINT IF EXISTS "OcrWebhookEndpoint_status_check";
ALTER TABLE "OcrWebhookEndpoint" ADD CONSTRAINT "OcrWebhookEndpoint_status_check" CHECK ("status" IN ('active','disabled'));
ALTER TABLE "OcrWebhookDelivery" DROP CONSTRAINT IF EXISTS "OcrWebhookDelivery_status_check";
ALTER TABLE "OcrWebhookDelivery" ADD CONSTRAINT "OcrWebhookDelivery_status_check" CHECK ("status" IN ('pending','delivered','failed'));

ALTER TABLE "OcrPromptVersion" DROP CONSTRAINT IF EXISTS "OcrPromptVersion_status_check";
ALTER TABLE "OcrPromptVersion" ADD CONSTRAINT "OcrPromptVersion_status_check" CHECK ("status" IN ('draft','live','retired'));
ALTER TABLE "OcrModelRoute" DROP CONSTRAINT IF EXISTS "OcrModelRoute_tier_check";
ALTER TABLE "OcrModelRoute" ADD CONSTRAINT "OcrModelRoute_tier_check" CHECK ("tier" IN ('fast','standard','high'));

-- ---------------------------------------------------------------------------
-- The ledger is append-only: rows are never updated or deleted, except that
-- account deletion may pseudonymise "userId" (architecture §15.5).

CREATE OR REPLACE FUNCTION "ocr_ledger_append_only"() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'OcrLedgerEntry is append-only' USING ERRCODE = 'restrict_violation';
  END IF;
  IF (NEW."id", NEW."accountId", NEW."bucketId", NEW."type", NEW."pages", NEW."reservationId", NEW."jobId",
      NEW."pageNo", NEW."reversesId", NEW."reason", NEW."idempotencyKey", NEW."createdAt")
     IS DISTINCT FROM
     (OLD."id", OLD."accountId", OLD."bucketId", OLD."type", OLD."pages", OLD."reservationId", OLD."jobId",
      OLD."pageNo", OLD."reversesId", OLD."reason", OLD."idempotencyKey", OLD."createdAt") THEN
    RAISE EXCEPTION 'OcrLedgerEntry is append-only' USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS "OcrLedgerEntry_append_only" ON "OcrLedgerEntry";
CREATE TRIGGER "OcrLedgerEntry_append_only" BEFORE UPDATE OR DELETE ON "OcrLedgerEntry"
  FOR EACH ROW EXECUTE FUNCTION "ocr_ledger_append_only"();
