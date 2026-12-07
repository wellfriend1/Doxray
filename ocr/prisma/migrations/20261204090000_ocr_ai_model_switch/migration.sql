-- QF-6400: the Admin AI model switch. Model ids and the model OCR runs on
-- are data, edited from the private Admin (Wellfriend OCR, AI models), never
-- fixed in code:
--
-- * "OcrAiModel" is the registry: each usable model with its provider model id,
--   display name, enabled flag, provider prices (micro-USD per million
--   tokens, used for cost records and the per-page AI budget; customer
--   credits do not depend on the model), limits and how the model turns
--   thinking off, and an optional AI budget per page (NULL: the worker's
--   default, WELLFRIEND_OCR_PAGE_BUDGET_MICRO_USD). A model is used only
--   after one tiny real call through the
--   OCR worker's own adapter and key passed ("probeStatus" = 'passed').
-- * "OcrAiModelSwitch" holds the active choice per feature ('ocr'): a registry
--   entry, or NULL for Off (new OCR jobs are refused with a plain message,
--   nothing is charged).
-- * "OcrJob"."aiModel" pins the model a job was admitted on, so a running
--   job finishes on the model it started with when the switch moves.
--
-- Additive and idempotent, OCR tables only, no foreign key out of OCR
-- (architecture §2.4.2), like `*_ocr_engine`. New tables get the runtime
-- role's grants from the database's default privileges.

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrAiModel" (
    "id" TEXT NOT NULL,
    "provider" TEXT NOT NULL,
    "providerModel" TEXT NOT NULL,
    "displayName" TEXT NOT NULL,
    "enabled" BOOLEAN NOT NULL DEFAULT false,
    "thinkingOff" TEXT NOT NULL,
    "thinkingOffMaxEffort" TEXT NOT NULL DEFAULT 'high',
    "maxOutputTokens" INTEGER NOT NULL,
    "maxImageLongEdge" INTEGER NOT NULL DEFAULT 1568,
    "contextTokens" INTEGER NOT NULL,
    "priceTiers" JSONB NOT NULL,
    "batchPercent" INTEGER NOT NULL DEFAULT 50,
    "pageBudgetMicroUsd" INTEGER,
    "probeStatus" TEXT NOT NULL DEFAULT 'pending',
    "probeDetail" TEXT,
    "probeRequestedAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "probeLeasedBy" TEXT,
    "probeLeasedUntil" TIMESTAMP(3),
    "probedAt" TIMESTAMP(3),
    "createdBy" TEXT NOT NULL,
    "updatedBy" TEXT NOT NULL,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrAiModel_pkey" PRIMARY KEY ("id"),
    CONSTRAINT "OcrAiModel_values_check" CHECK (
        "provider" = 'anthropic'
        AND "providerModel" ~ '^[a-z0-9][a-z0-9._-]{0,127}$'
        AND length("displayName") BETWEEN 1 AND 80
        AND "thinkingOff" IN ('disabled', 'between_tools', 'never')
        AND "thinkingOffMaxEffort" IN ('low', 'medium', 'high', 'xhigh', 'max')
        AND "maxOutputTokens" BETWEEN 1024 AND 1000000
        AND "maxImageLongEdge" BETWEEN 256 AND 8192
        AND "contextTokens" BETWEEN 8192 AND 100000000
        AND jsonb_typeof("priceTiers") = 'array'
        AND jsonb_array_length("priceTiers") BETWEEN 1 AND 4
        AND "batchPercent" BETWEEN 1 AND 100
        AND ("pageBudgetMicroUsd" IS NULL OR "pageBudgetMicroUsd" BETWEEN 1000 AND 10000000)
        AND "probeStatus" IN ('pending', 'testing', 'passed', 'failed')
    )
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrAiModel_provider_providerModel_key" ON "OcrAiModel"("provider", "providerModel");
CREATE INDEX IF NOT EXISTS "OcrAiModel_probeStatus_probeRequestedAt_idx" ON "OcrAiModel"("probeStatus", "probeRequestedAt");

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrAiModelSwitch" (
    "feature" TEXT NOT NULL,
    "modelId" TEXT,
    "revision" INTEGER NOT NULL DEFAULT 1,
    "updatedBy" TEXT NOT NULL,
    "reason" TEXT,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrAiModelSwitch_pkey" PRIMARY KEY ("feature"),
    CONSTRAINT "OcrAiModelSwitch_feature_check" CHECK ("feature" IN ('ocr'))
);

-- AddForeignKey
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'OcrAiModelSwitch_modelId_fkey') THEN
        ALTER TABLE "OcrAiModelSwitch" ADD CONSTRAINT "OcrAiModelSwitch_modelId_fkey"
            FOREIGN KEY ("modelId") REFERENCES "OcrAiModel"("id") ON DELETE RESTRICT ON UPDATE CASCADE;
    END IF;
END $$;

-- The model a job was admitted on (`anthropic/<provider model id>`); NULL
-- for jobs admitted before the switch existed and for test-key sample jobs.
ALTER TABLE "OcrJob" ADD COLUMN IF NOT EXISTS "aiModel" TEXT;

-- Seed: the registry starts with the two models the owner asked for, and
-- OCR stays on the model production runs today (read on 2026-11-20: every
-- worker on its built-in routes, every model call on Haiku 5.5). Haiku 5.5
-- has served production OCR since 2026-11-01, so it starts tested; Sonnet
-- 5.5 starts untested: the first OCR worker to see it makes the one tiny
-- test call, and only then can Admin switch OCR to it. Prices are the
-- provider's published prices (Haiku 5.5: $0.10 / $0.50 per MTok up to a
-- 100K-token prompt, $0.50 / $2.50 above; Sonnet 5.5: $2 / $10, cache
-- reads $0.10; 5-minute cache writes 1.25x input; batch half price).
--
-- AI budget per page: the engine refuses a call whose worst case (its
-- longest answer at the output price) no longer fits the page's budget.
-- The worker's default ($0.02) is about 8.6 times Haiku 5.5's dearest
-- reading call (4,000 output and about 3,300 image tokens: $0.0023), but
-- below one Sonnet 5.5 reading call ($0.047), so Sonnet on the default
-- would stop every page. The seed gives Sonnet the same headroom at its
-- own prices, $0.40 a page; its measured average is about $0.013 a page.
-- The owner can change it in Admin. Haiku keeps the default (NULL).
INSERT INTO "OcrAiModel" ("id", "provider", "providerModel", "displayName", "enabled", "thinkingOff", "thinkingOffMaxEffort",
    "maxOutputTokens", "maxImageLongEdge", "contextTokens", "priceTiers", "batchPercent", "pageBudgetMicroUsd", "probeStatus", "probeDetail",
    "probedAt", "createdBy", "updatedBy", "updatedAt")
VALUES
    ('aimodel_seed_haiku', 'anthropic', 'claude-haiku-5-5', 'Haiku', true, 'disabled', 'high',
     128000, 1568, 1000000,
     '[{"upToPromptTokens": 100000, "input": 100000, "output": 500000, "cacheRead": 10000, "cacheWrite": 125000},
       {"upToPromptTokens": null, "input": 500000, "output": 2500000, "cacheRead": 50000, "cacheWrite": 625000}]'::jsonb,
     50, NULL, 'passed', 'Seeded: production OCR has run on this model since 2026-11-01.',
     CURRENT_TIMESTAMP, 'migration:qf6400', 'migration:qf6400', CURRENT_TIMESTAMP),
    ('aimodel_seed_sonnet', 'anthropic', 'claude-sonnet-5-5', 'Sonnet', true, 'between_tools', 'high',
     128000, 1568, 1000000,
     '[{"upToPromptTokens": null, "input": 2000000, "output": 10000000, "cacheRead": 100000, "cacheWrite": 2500000}]'::jsonb,
     50, 400000, 'pending', NULL,
     NULL, 'migration:qf6400', 'migration:qf6400', CURRENT_TIMESTAMP)
ON CONFLICT DO NOTHING;

INSERT INTO "OcrAiModelSwitch" ("feature", "modelId", "revision", "updatedBy", "reason", "updatedAt")
VALUES ('ocr', 'aimodel_seed_haiku', 1, 'migration:qf6400', 'The model production OCR ran on when the switch was added.', CURRENT_TIMESTAMP)
ON CONFLICT DO NOTHING;
