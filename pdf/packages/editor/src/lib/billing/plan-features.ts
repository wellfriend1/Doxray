/**
 * QF-9271: the website's reader of the one plan-feature list, `shared/plan-features.json`. The Rust gates
 * (`wf_foundation::plan_features`) read the same file and decide every refusal; this module only displays it:
 * the Pricing rows, the Billing docs section, the Admin plan matrix, the refusal text and the analytics window note.
 */
import catalogue from "../../../shared/plan-features.json" with { type: "json" };

export type PlanTier = "FREE" | "D1" | "D2" | "D3";
export type PlanFeature = {
  id: string;
  label: string;
  description: string;
  minTier: PlanTier | null;
  team: boolean;
  scope: "account" | "organisation";
  live: boolean;
  kind?: "window";
  upgradeMessage?: string;
  note?: string;
};
export type AnalyticsWindowView = { windowDays: number; longestWindowDays: number; earliest: string; capped: boolean };

/** The registry code of every plan-feature refusal (403). */
export const PLAN_FEATURE_REQUIRED = "PLAN_FEATURE_REQUIRED";
export const PLAN_TIERS = catalogue.tiers as unknown as PlanTier[];
export const PLAN_FEATURES = catalogue.features as unknown as PlanFeature[];
/** Where a refused customer chooses a plan. */
export const PLAN_BILLING_HREF = catalogue.billingHref;
const WINDOWS = catalogue.analyticsWindowDays as unknown as Record<PlanTier | "TEAM", number>;
const LABELS = catalogue.tierLabels as unknown as Record<PlanTier | "TEAM", string>;

export function tierLabel(tier: PlanTier | "TEAM"): string {
  return LABELS[tier] ?? tier;
}

export function tierRank(tier: string | null | undefined): number {
  const index = PLAN_TIERS.indexOf((tier ?? "").toUpperCase() as PlanTier);
  return index < 0 ? 0 : index;
}

export function planFeature(id: string): PlanFeature | null {
  return PLAN_FEATURES.find((feature) => feature.id === id) ?? null;
}

/** Whether a live feature is part of `tier` (window features are part of every tier). */
export function planFeatureIncluded(feature: PlanFeature, tier: PlanTier): boolean {
  if (!feature.live) return false;
  if (feature.kind === "window") return true;
  return feature.minTier !== null && tierRank(tier) >= tierRank(feature.minTier);
}

/** "Developer D2 and above" (with "and the Team plan" for organisation features). */
export function planFeatureHint(id: string): string | null {
  const feature = planFeature(id);
  if (!feature?.minTier || feature.kind === "window") return null;
  return feature.scope === "organisation" && feature.team ? `${tierLabel(feature.minTier)} and the Team plan` : `${tierLabel(feature.minTier)} and above`;
}

/** The feature's own sentence, the same one the server sends as `suggestedAction`. */
export function planFeatureMessage(id: string): string | null {
  const feature = planFeature(id);
  if (!feature?.minTier || !feature.upgradeMessage) return null;
  return feature.upgradeMessage.replace("{tier}", tierLabel(feature.minTier));
}

/** Days of analytics history a tier (or a Team organisation) can see. */
export function analyticsWindowDays(tier: PlanTier | "TEAM"): number {
  return WINDOWS[tier];
}

/** "Showing the last 90 days. Developer D1 and above can see 365 days." when the window shortened the report. */
export function analyticsWindowNote(window: AnalyticsWindowView | null | undefined): string | null {
  if (!window?.capped || window.windowDays >= window.longestWindowDays) return null;
  const tier = PLAN_TIERS.find((candidate) => WINDOWS[candidate] >= window.longestWindowDays);
  const longer = tier ? `${tierLabel(tier)} and above can see ${window.longestWindowDays} days.` : `Longer plans can see ${window.longestWindowDays} days.`;
  return `Showing the last ${window.windowDays} days. ${longer}`;
}

/** The plan-feature rows of a Pricing card: only what the tier gets, from the live entries. */
export function planFeatureLimitRows(tier: PlanTier): { label: string; value: string }[] {
  return PLAN_FEATURES.filter((feature) => planFeatureIncluded(feature, tier)).map((feature) => ({
    label: feature.label,
    value: feature.kind === "window" ? `${analyticsWindowDays(tier)} days` : "Included",
  }));
}

/**
 * QF-9273: the few plan-feature rows a Pricing card headlines, from the same live entries as `planFeatureLimitRows`.
 * The features a tier adds at its own level come first (the highest minimum tier first); the full list stays in the
 * Billing docs.
 */
export function planFeatureHeadlineRows(tier: PlanTier, max: number): { label: string; value: string }[] {
  const rank = (feature: PlanFeature) => (feature.kind === "window" || feature.minTier === null ? -1 : tierRank(feature.minTier));
  return PLAN_FEATURES.filter((feature) => planFeatureIncluded(feature, tier))
    .map((feature, index) => ({ feature, index }))
    .sort((a, b) => rank(b.feature) - rank(a.feature) || a.index - b.index)
    .slice(0, max)
    .map(({ feature }) => ({ label: feature.label, value: feature.kind === "window" ? `${analyticsWindowDays(tier)} days` : "Included" }));
}

/** The Billing docs "Plan features" bullets, from the live entries. */
export function planFeatureDocsBullets(): string[] {
  return PLAN_FEATURES.filter((feature) => feature.live).map((feature) => {
    if (feature.kind === "window") {
      const days = PLAN_TIERS.map((tier) => `${tierLabel(tier)} ${analyticsWindowDays(tier)} days`).join(", ");
      return `${feature.label}: ${days}, a Team organisation ${analyticsWindowDays("TEAM")} days. ${feature.description}`;
    }
    const team = !feature.team ? "" : feature.scope === "organisation" ? " An organisation on the Team plan includes it." : " A Team seat includes it inside its organisation.";
    return `${feature.label}: ${planFeatureHint(feature.id)}. ${feature.description}${team}`;
  });
}

function record(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : {};
}

/**
 * The customer sentence for a `PLAN_FEATURE_REQUIRED` body (flat or nested `{ error: … }`), from its
 * `details.feature`, else its `suggestedAction`; `null` for any other body.
 */
export function planFeatureRefusalText(body: unknown): string | null {
  const flat = record(body);
  const nested = record(flat.error);
  const error = Object.keys(nested).length ? { ...flat, ...nested } : flat;
  if (error.code !== PLAN_FEATURE_REQUIRED) return null;
  const feature = record(error.details).feature;
  const fromList = typeof feature === "string" ? planFeatureMessage(feature) : null;
  if (fromList) return fromList;
  if (typeof error.suggestedAction === "string" && error.suggestedAction) return error.suggestedAction;
  return typeof error.message === "string" && error.message ? error.message : "This is part of a higher plan. Choose a plan in Billing.";
}

/** A refusal thrown by a client adapter, so the page can offer the way to Billing. */
export class PlanFeatureRequiredError extends Error {
  readonly code = PLAN_FEATURE_REQUIRED;
  constructor(message: string) {
    super(message);
    this.name = "PlanFeatureRequiredError";
  }
}

/** The error to throw for a refused response body, or `null` when it is not a plan-feature refusal. */
export function planFeatureRequiredError(body: unknown): PlanFeatureRequiredError | null {
  const text = planFeatureRefusalText(body);
  return text ? new PlanFeatureRequiredError(text) : null;
}

/** The feedback link to Billing for a plan-feature refusal, else `null`. */
export function planFeatureAction(error: unknown): { href: string; label: string } | null {
  const code = error && typeof error === "object" && "code" in error ? (error as { code: unknown }).code : null;
  return code === PLAN_FEATURE_REQUIRED ? { href: PLAN_BILLING_HREF, label: "Choose a plan in Billing" } : null;
}
