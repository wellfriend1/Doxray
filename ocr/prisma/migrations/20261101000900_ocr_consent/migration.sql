-- Wellfriend OCR AI-processing agreement (docs/ocr/architecture.md §14.4):
-- the agreement versions a person accepted, each with the SHA-256 of the
-- exact text accepted (`wf_ocr::consent`). Browser jobs need the current
-- version once the owner's wording is in force. Additive and idempotent, OCR
-- tables only, no foreign key out of OCR (§2.4.2), like `*_ocr_engine`.

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrConsent" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "agreementVersion" TEXT NOT NULL,
    "textSha256" TEXT NOT NULL,
    "acceptedAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,

    CONSTRAINT "OcrConsent_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrConsent_userId_agreementVersion_textSha256_key" ON "OcrConsent"("userId", "agreementVersion", "textSha256");

ALTER TABLE "OcrConsent" DROP CONSTRAINT IF EXISTS "OcrConsent_values_check";
ALTER TABLE "OcrConsent" ADD CONSTRAINT "OcrConsent_values_check"
  CHECK ("agreementVersion" ~ '^[A-Za-z0-9._-]{1,64}$' AND "textSha256" ~ '^[0-9a-f]{64}$');
