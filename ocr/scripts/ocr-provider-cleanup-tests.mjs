// QF-1883: OCR runs in AI mode only (owner decision, Mark 2). No local OCR
// engine or premium OCR provider is hosted, so no runtime, install script,
// sandbox profile or env allowlist may bring them back; every OCR path requires
// the AI processing agreement and has no classic fallback; and the one OCR price
// in shared/pricing/credit-prices.json is applied identically by every runtime.
import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { test } from "node:test";

import { aiEngineCredits, ocrCredits, OCR_PRICE_SUMMARY } from "../src/lib/credits/costs.ts";

const read = (file) => readFileSync(file, "utf8");

function walk(dir, extensions, out = []) {
  for (const name of readdirSync(dir)) {
    if (name === "node_modules" || name === "__pycache__" || name.startsWith(".")) continue;
    const full = path.join(dir, name);
    if (statSync(full).isDirectory()) walk(full, extensions, out);
    else if (extensions.some((extension) => name.endsWith(extension))) out.push(full);
  }
  return out;
}

const prices = JSON.parse(read("shared/pricing/credit-prices.json"));
const fixture = JSON.parse(read("shared/pricing/ocr-credit-examples.fixture.json"));

// The repository-wide guard for the retired local OCR engine is QF-2106 in
// scripts/code-quality-feedback-loop-tests.mjs.
test("no local OCR engine or Textract runtime, dependency, install step, sandbox rule or env entry remains", () => {
  const runtime = [
    ...walk("services/wellfriend-execution-rs/tools-worker/src", [".rs"]),
    "services/wellfriend-execution-rs/tools-worker/Cargo.toml",
    "infra/worker-sandbox/apparmor/wellfriend-tools-go",
    "infra/worker-sandbox/worker-env-allowlists",
    ".github/workflows/ci.yml",
    ".gitlab-ci.yml",
    ".env.example",
    "scripts/backend-refactor-phase4-test-vps.sh",
  ];
  for (const file of runtime) {
    const source = read(file);
    assert.doesNotMatch(source, /textract|boto3/i, `${file} still references the premium OCR provider`);
  }
  for (const removed of [
    "src/lib/providers/textract-adapter.ts",
    "workers/python",
  ]) {
    assert.equal(existsSync(removed), false, `${removed} must stay deleted`);
  }
  const executorCatalog = read("src/lib/tool-execution/executor-catalog.ts");
  assert.doesNotMatch(executorCatalog, /"AWS Textract"/);
  // The OCR backend keeps its persisted routing key but names the AI engine.
  assert.match(executorCatalog, /\{ key: "tesseract", displayName: "Wellfriend AI OCR"/);
});

test("every OCR path is AI mode with the agreement gate and no classic fallback", () => {
  const meteringAI = read("services/wellfriend-tools-go/internal/metering/ai_engine.go");
  const admission = read("services/wellfriend-tools-go/internal/httpapi/handlers/ai_processing.go");
  const modes = read("services/wellfriend-execution-rs/tools-worker/src/ai/modes.rs");
  const toolModes = read("services/wellfriend-execution-rs/tools-worker/src/ai/tool_modes.rs");
  const classicOcr = read("services/wellfriend-execution-rs/tools-worker/src/tools/mod.rs");
  const extraction = read("services/wellfriend-execution-rs/tools-worker/src/tools/extract.rs");
  const split = read("services/wellfriend-execution-rs/tools-worker/src/tools/structural.rs");
  // Go: OCR requests are always AI mode and refuse the classic engine.
  assert.match(meteringAI, /func OCRRequested\(toolID string, params map\[string\]any\) bool/);
  assert.match(meteringAI, /if OCRRequested\(toolID, params\) \{\s+return true\s+\}/);
  assert.match(meteringAI, /params\["fallback"\] = "none"/);
  assert.match(meteringAI, /OCRClassicRetiredCode = "OCR_CLASSIC_ENGINE_RETIRED"/);
  assert.match(admission, /metering\.NormalizeOCRRequest\(toolID, params\)/);
  assert.ok(admission.indexOf("NormalizeOCRRequest") < admission.indexOf(`http.StatusForbidden, "AI_PROCESSING_NOT_ENABLED"`), "OCR is normalized before the agreement gate");
  // The Rust tools worker mirrors the predicate and never falls back for OCR.
  assert.match(modes, /pub fn ocr_requested\(tool: &str, params: &Params\) -> bool/);
  assert.match(modes, /pub fn fallback_allowed\(params: &Params, tool: &str\) -> bool \{\s+if ocr_requested\(tool, params\) \{\s+return false;/);
  assert.match(toolModes, /let allow_fallback = fallback_allowed\(params, tool\);/);
  for (const source of [classicOcr, extraction, split]) assert.match(source, /OCR_CLASSIC_ENGINE_RETIRED/);
  // The registered refusal code exists for the classic engine.
  const registry = JSON.parse(read("shared/error-codes.json"));
  const retired = registry.entries.find((entry) => entry.code === "OCR_CLASSIC_ENGINE_RETIRED");
  assert.equal(retired?.httpStatus, 400);
});

test("the public catalog offers OCR in AI mode only", () => {
  const weights = read("src/lib/developer-api/tool-weights.ts");
  const ocrBlock = weights.slice(weights.indexOf('  "ocr-pdf": ['), weights.indexOf('  "url-to-pdf": ['));
  assert.doesNotMatch(ocrBlock, /standard-ocr|premium-ocr|"language"/);
  assert.match(weights, /export const OCR_ENGINE_PARAMS: ApiToolParam\[\] = \[\s+\{ name: "engine", type: "enum"[^\n]*options: \["ai"\], example: "ai", default: "ai" \}/);
  assert.match(weights, /\{ name: "fallback", type: "enum"[^\n]*options: \["none"\], example: "none", default: "none" \}/);
  assert.match(weights, /toolId === "ocr-pdf" \? OCR_ENGINE_PARAMS : AI_ENGINE_PARAMS/);
  const catalog = read("services/wellfriend-tools-go/internal/developerapi/catalog_generated.json");
  assert.doesNotMatch(catalog, /standard-ocr|premium-ocr/);
});

test("one OCR price, read from the shared file, matches the owner's examples in every runtime", () => {
  assert.equal(prices.standardOcr, undefined);
  assert.equal(prices.premiumOcr, undefined);
  assert.deepEqual(
    { base: prices.ocr.baseCredits, included: prices.ocr.includedPages, factor: prices.ocr.extraPageFactor, tools: prices.ocr.toolIds },
    { base: 5, included: 15, factor: 0.7, tools: ["ocr-pdf"] },
  );
  const examples = new Map(fixture.examples.map((example) => [example.pages, example.credits]));
  assert.deepEqual([15, 16, 20, 100].map((pages) => examples.get(pages)), [5, 9, 23, 303]);
  for (const { pages, credits } of fixture.examples) {
    assert.equal(ocrCredits(pages), credits, `TypeScript ocrCredits(${pages})`);
    assert.equal(aiEngineCredits(pages, "ocr-pdf"), credits, `TypeScript aiEngineCredits(${pages}, ocr-pdf)`);
  }
  assert.match(OCR_PRICE_SUMMARY, /5 credits for up to 15 pages, then 3\.5 credits per additional page, rounded up per job/);
  // The other AI tools keep their per-page rate.
  assert.equal(aiEngineCredits(20, "pdf-to-text"), 4);
  // Go reads a generated copy and asserts the same fixture; the Rust tools
  // worker compiles the shared file in and asserts the owner's examples.
  assert.match(read("services/wellfriend-tools-go/internal/metering/credit_prices_test.go"), /ocr-credit-examples\.fixture\.json/);
  const workerPrices = read("services/wellfriend-execution-rs/tools-worker/src/ai/provider.rs");
  assert.match(workerPrices, /shared\/pricing\/credit-prices\.json/);
  for (const [pages, credits] of [[15, 5], [16, 9], [20, 23], [100, 303]]) {
    assert.match(workerPrices, new RegExp(`assert_eq!\\(ocr_credits_for_pages\\(${pages}\\), ${credits}\\);`));
  }
  const costs = read("src/lib/credits/costs.ts");
  assert.match(costs, /from "\.\.\/\.\.\/\.\.\/shared\/pricing\/credit-prices\.json" with \{ type: "json" \}/);
  assert.doesNotMatch(costs, /standardOcr|premiumOcr/);
});

test("the dashboard prices OCR and leaves AI processing to the Terms and Privacy Policy", () => {
  // QF-2149, QF-2292: AI processing is part of the Terms and Privacy Policy
  // only; no dashboard panel, banner or prompt repeats it.
  assert.ok(!existsSync("src/components/dashboard/ai-processing-terms.tsx"));
  assert.doesNotMatch(read("src/app/dashboard/developer-api/developer-api-view.tsx"), /AI processing|ai-processing/);
});

test("the ledger records the AI-only OCR rule", () => {
  const ledger = read("docs/audits/code-quality-feedback-loop.md");
  const entry = ledger.split("## QF-1883 - ")[1]?.split("## QF-")[0] ?? "";
  for (const field of ["Observed failure:", "Shared root cause:", "Prevention rule:", "Enforcement:", "Status:"]) assert.ok(entry.includes(field), field);
});
