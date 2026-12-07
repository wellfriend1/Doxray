ALTER TABLE "OcrAiModel"
    DROP CONSTRAINT "OcrAiModel_values_check",
    ADD CONSTRAINT "OcrAiModel_values_check" CHECK (
    (
        ("provider" = 'anthropic' AND "providerModel" ~ '^[a-z0-9][a-z0-9._-]{0,127}$')
        OR ("provider" = 'openrouter' AND length("providerModel") <= 128
            AND "providerModel" ~ '^[a-z0-9][a-z0-9._-]*/[a-z0-9][a-z0-9._-]*$')
    )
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
);
