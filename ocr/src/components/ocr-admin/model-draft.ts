/**
 * QF-6400: the Admin AI model form's draft and the body it sends to
 * `POST /api/admin/ocr/models` (`wf-admin` `ai_models`). Prices are edited in
 * US dollars per million tokens and stored by the server as micro-USD; no
 * model id or price is written here: every value comes from the registry or
 * the owner.
 */
import type { OcrAiModel, OcrAiModelPriceTier } from "@/lib/page-data/ocr-admin";

export const OCR_THINKING_OFF = ["disabled", "between_tools", "never"] as const;
export type OcrThinkingOff = (typeof OCR_THINKING_OFF)[number];
export const OCR_THINKING_EFFORTS = ["low", "medium", "high", "xhigh", "max"] as const;
export type OcrThinkingEffort = (typeof OCR_THINKING_EFFORTS)[number];

/** One price band as typed: dollars per million tokens, as text until sent. */
export type OcrPriceBandDraft = {
  upToPromptTokens: string;
  input: string;
  output: string;
  cacheRead: string;
  cacheWrite: string;
};

export type OcrModelDraft = {
  providerModel: string;
  displayName: string;
  enabled: boolean;
  thinkingOff: OcrThinkingOff;
  thinkingOffMaxEffort: OcrThinkingEffort;
  maxOutputTokens: string;
  maxImageLongEdge: string;
  contextTokens: string;
  batchPercent: string;
  /** Dollars per page; empty: the OCR worker's default. */
  pageBudgetUsd: string;
  bands: OcrPriceBandDraft[];
};

/** The OCR worker's AI budget per page when the registry entry sets none (`WELLFRIEND_OCR_PAGE_BUDGET_MICRO_USD`'s default). */
export const OCR_DEFAULT_PAGE_BUDGET_USD = 0.02;

/** The provider's model id rule (the server and the database check it too). */
export const OCR_MODEL_ID_PATTERN = /^(?=.{1,128}$)[a-z0-9][a-z0-9._-]*(?:\/[a-z0-9][a-z0-9._-]*)?$/;

const MICRO = 1_000_000;

/** Micro-USD per million tokens as dollars, without float noise. */
export function ocrDollars(micro: number): string {
  return String(Math.round(micro) / MICRO);
}

function band(tier: OcrAiModelPriceTier): OcrPriceBandDraft {
  return {
    upToPromptTokens: tier.upToPromptTokens === null ? "" : String(tier.upToPromptTokens),
    input: ocrDollars(tier.input),
    output: ocrDollars(tier.output),
    cacheRead: ocrDollars(tier.cacheRead),
    cacheWrite: ocrDollars(tier.cacheWrite),
  };
}

/** An empty form for a new model: the size defaults OCR's requests fit in, no prices. */
export function ocrNewModelDraft(): OcrModelDraft {
  return {
    providerModel: "",
    displayName: "",
    enabled: true,
    thinkingOff: "disabled",
    thinkingOffMaxEffort: "high",
    maxOutputTokens: "128000",
    maxImageLongEdge: "1568",
    contextTokens: "1000000",
    batchPercent: "50",
    pageBudgetUsd: "",
    bands: [{ upToPromptTokens: "", input: "", output: "", cacheRead: "", cacheWrite: "" }],
  };
}

/** The form for an existing registry entry. */
export function ocrModelDraftOf(model: OcrAiModel): OcrModelDraft {
  return {
    providerModel: model.providerModel,
    displayName: model.displayName,
    enabled: model.enabled,
    thinkingOff: model.thinkingOff,
    thinkingOffMaxEffort: model.thinkingOffMaxEffort,
    maxOutputTokens: String(model.maxOutputTokens),
    maxImageLongEdge: String(model.maxImageLongEdge),
    contextTokens: String(model.contextTokens),
    batchPercent: String(model.batchPercent),
    pageBudgetUsd: model.pageBudgetMicroUsd === null ? "" : ocrDollars(model.pageBudgetMicroUsd),
    bands: model.priceTiers.map(band),
  };
}

export type OcrModelProblem = { field: string; text: string };

function whole(text: string, field: string, label: string, min: number, max: number, problems: OcrModelProblem[]): number {
  const value = Number(text.trim());
  if (!/^\d+$/.test(text.trim()) || value < min || value > max) {
    problems.push({ field, text: `${label} must be a whole number from ${min.toLocaleString("en-US")} to ${max.toLocaleString("en-US")}.` });
  }
  return value;
}

function price(text: string, field: string, label: string, problems: OcrModelProblem[]): number {
  const value = Number(text.trim());
  if (!text.trim() || !Number.isFinite(value) || value <= 0 || value > 1000) {
    problems.push({ field, text: `${label} must be above $0 and at most $1,000 per million tokens.` });
  }
  return value;
}

function budget(text: string, problems: OcrModelProblem[]): number | null {
  if (!text.trim()) return null;
  const value = Number(text.trim());
  if (!Number.isFinite(value) || value < 0.001 || value > 10) {
    problems.push({ field: "pageBudgetUsd", text: "The AI budget per page must be from $0.001 to $10, or empty for the default." });
  }
  return value;
}

/** The AI budget per page a model runs with, in dollars. */
export function ocrPageBudgetUsd(model: { pageBudgetMicroUsd: number | null }): number {
  return model.pageBudgetMicroUsd === null ? OCR_DEFAULT_PAGE_BUDGET_USD : model.pageBudgetMicroUsd / MICRO;
}

/**
 * The `model` object the server takes, or the problems that stop it being
 * sent. Bands: ascending limits, only the last one without a limit.
 */
export function ocrModelBodyOf(draft: OcrModelDraft, adding: boolean): { model: Record<string, unknown>; providerModel: string; problems: OcrModelProblem[] } {
  const problems: OcrModelProblem[] = [];
  const providerModel = draft.providerModel.trim();
  if (adding && !OCR_MODEL_ID_PATTERN.test(providerModel)) {
    problems.push({ field: "providerModel", text: "Enter the exact model ID, including publisher/model for a namespaced ID." });
  }
  const displayName = draft.displayName.trim();
  if (!displayName || displayName.length > 80) problems.push({ field: "displayName", text: "Give the model a display name of up to 80 characters." });
  if (!draft.bands.length || draft.bands.length > 4) problems.push({ field: "bands", text: "Give one to four price bands." });
  let last = 0;
  const priceTiers = draft.bands.map((item, index) => {
    const final = index === draft.bands.length - 1;
    const name = `Band ${index + 1}`;
    let upToPromptTokens: number | null = null;
    if (final) {
      if (item.upToPromptTokens.trim()) problems.push({ field: `bands.${index}.upToPromptTokens`, text: `${name}: the last band has no prompt limit.` });
    } else {
      upToPromptTokens = whole(item.upToPromptTokens, `bands.${index}.upToPromptTokens`, `${name} prompt limit`, 1_000, 100_000_000, problems);
      if (upToPromptTokens <= last) problems.push({ field: `bands.${index}.upToPromptTokens`, text: `${name}: prompt limits must increase.` });
      last = upToPromptTokens;
    }
    return {
      upToPromptTokens,
      input: price(item.input, `bands.${index}.input`, `${name} input`, problems),
      output: price(item.output, `bands.${index}.output`, `${name} output`, problems),
      cacheRead: price(item.cacheRead, `bands.${index}.cacheRead`, `${name} cache read`, problems),
      cacheWrite: price(item.cacheWrite, `bands.${index}.cacheWrite`, `${name} cache write`, problems),
    };
  });
  const model = {
    displayName,
    enabled: draft.enabled,
    thinkingOff: draft.thinkingOff,
    thinkingOffMaxEffort: draft.thinkingOffMaxEffort,
    maxOutputTokens: whole(draft.maxOutputTokens, "maxOutputTokens", "Longest answer", 1_024, 1_000_000, problems),
    maxImageLongEdge: whole(draft.maxImageLongEdge, "maxImageLongEdge", "Largest image edge", 256, 8_192, problems),
    contextTokens: whole(draft.contextTokens, "contextTokens", "Context window", 8_192, 100_000_000, problems),
    batchPercent: whole(draft.batchPercent, "batchPercent", "Batch price", 1, 100, problems),
    pageBudgetUsd: budget(draft.pageBudgetUsd, problems),
    priceTiers,
  };
  return { model, providerModel, problems };
}

/** What the model's test call says, in a few words. */
export function ocrProbeLabel(model: Pick<OcrAiModel, "probeStatus" | "probeDetail">): string {
  switch (model.probeStatus) {
    case "passed":
      return "Tested";
    case "failed":
      return `Test failed${model.probeDetail ? `: ${model.probeDetail}` : ""}`;
    case "testing":
      return "Testing now";
    default:
      return "Waiting for its test call";
  }
}

/** Dollars per page, short. */
export function ocrUsd(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return "$0";
  return value >= 0.01 ? `$${value.toFixed(3)}` : `$${value.toFixed(5)}`;
}

/** A price band in one line: `$2 / $10 per million tokens (cache $0.1 / $2.5)`. */
export function ocrPriceLine(tier: OcrAiModelPriceTier): string {
  const limit = tier.upToPromptTokens === null ? "" : ` up to ${tier.upToPromptTokens.toLocaleString("en-US")} prompt tokens`;
  return `$${ocrDollars(tier.input)} in / $${ocrDollars(tier.output)} out per million tokens${limit} (cache read $${ocrDollars(tier.cacheRead)}, write $${ocrDollars(tier.cacheWrite)})`;
}
