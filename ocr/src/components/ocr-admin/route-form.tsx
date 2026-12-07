"use client";

import * as React from "react";
import { ArrowDown, ArrowUp, Plus, X } from "lucide-react";

import { Alert } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { FormField } from "@/components/ui/form-field";
import { Input } from "@/components/ui/input";
import { PremiumSelect, type PremiumSelectOption } from "@/components/ui/premium-select";
import { Segmented } from "@/components/ui/segmented";
import type { OcrEngineModel } from "@/lib/page-data/ocr-admin";

import {
  OCR_DEFAULT_TILE_MIN_TEXT_HEIGHT_PX,
  OCR_ROUTE_ROLES,
  ocrMoved,
  ocrNewRoute,
  ocrNewStep,
  ocrRouteFieldKey,
  type OcrPlacedProblems,
  type OcrRouteDraft,
  type OcrRouteMode,
  type OcrRouteRole,
  type OcrRoutesDraft,
  type OcrRouteTier,
  type OcrStepDraft,
  type OcrStepEffort,
  type OcrStepThinking,
} from "./route-draft";

const ROLE_LABELS: Record<OcrRouteRole, string> = {
  transcribe: "Transcribe",
  transcribe_region: "Transcribe a region",
  reread: "Re-read",
  consensus_read: "Consensus read",
  layout_hint: "Layout hint",
  table_structure: "Table structure",
  classify: "Classify",
  extract: "Extract",
  repair: "Repair",
  build_schema: "Build a schema",
  verify: "Verify",
};
const TIERS: Array<{ value: OcrRouteTier; label: string }> = [
  { value: "fast", label: "Fast" },
  { value: "standard", label: "Standard" },
  { value: "high", label: "High" },
];
const MODES: Array<{ value: OcrRouteMode; label: string }> = [
  { value: "cascade", label: "Cascade" },
  { value: "ensemble", label: "Ensemble" },
];
const RUNS: Array<{ value: OcrStepDraft["runs"]; label: string }> = [
  { value: "chain", label: "In the route" },
  { value: "shadow", label: "Shadow" },
];
const EFFORTS: Array<{ value: OcrStepEffort; label: string }> = [
  { value: "low", label: "Low" },
  { value: "medium", label: "Medium" },
  { value: "high", label: "High" },
  { value: "xhigh", label: "X-high" },
  { value: "max", label: "Max" },
];
const THINKING: Array<{ value: OcrStepThinking; label: string }> = [
  { value: "off", label: "Off" },
  { value: "adaptive", label: "Adaptive" },
];

const problemText = (problems: string[] | undefined) => (problems?.length ? problems.join(" ") : undefined);

/** A labelled radio `Segmented` with its help and the problems that name it. */
function Choice<T extends string>({ id, label, help, options, value, onChange, problems, disabled }: {
  id: string; label: string; help?: string; options: Array<{ value: T; label: string }>; value: T; onChange: (value: T) => void; problems?: string[]; disabled?: boolean;
}) {
  const error = problemText(problems);
  return (
    <div className="grid min-w-0 content-start gap-1.5">
      <span id={`${id}-label`} className="wf-field-label">{label}</span>
      <Segmented<T>
        semantics="radio"
        ariaLabel={label}
        ariaDescribedBy={[help ? `${id}-help` : "", error ? `${id}-error` : ""].filter(Boolean).join(" ") || undefined}
        options={options.map((option) => ({ ...option, disabled }))}
        value={value}
        onChange={onChange}
      />
      {help ? <p id={`${id}-help`} className="text-help text-[var(--text-tertiary)]">{help}</p> : null}
      {error ? <p id={`${id}-error`} className="text-help font-semibold text-[var(--text-danger)]">{error}</p> : null}
    </div>
  );
}

/**
 * The model routes as a form, by role (architecture §7.1): each route's tier,
 * tenant and strategy, and its steps in fallback order with the model picked
 * from the registered models and every step setting as a typed field. Each
 * problem the server's validator names is shown at its field.
 */
export function OcrRouteForm({ draft, onChange, models, placed, disabled }: {
  draft: OcrRoutesDraft;
  onChange: (next: OcrRoutesDraft, structural: boolean) => void;
  models: OcrEngineModel[];
  placed: OcrPlacedProblems;
  disabled: boolean;
}) {
  const id = React.useId();
  const setRoutes = (routes: OcrRouteDraft[], structural: boolean) => onChange({ ...draft, routes }, structural);
  const setRoute = (routeId: string, change: (route: OcrRouteDraft) => OcrRouteDraft, structural = false) =>
    setRoutes(draft.routes.map((route) => (route.id === routeId ? change(route) : route)), structural);
  const setStep = (routeId: string, stepId: string, change: Partial<OcrStepDraft>) =>
    setRoute(routeId, (route) => ({ ...route, steps: route.steps.map((step) => (step.id === stepId ? { ...step, ...change } : step)) }));
  const known = new Map(models.map((model) => [model.key, model]));
  const modelOptions = (current: string): PremiumSelectOption[] => [
    ...models.map((model) => ({ value: model.key, label: model.key, description: `Workers running the ${model.engine} engine · up to ${model.max_output_tokens.toLocaleString("en")} output tokens, ${model.max_image_long_edge} px images` })),
    ...(current && !known.has(current) ? [{ value: current, label: current, description: "No worker engine registers this model: workers refuse a table that names it." }] : []),
  ];
  const fieldProblems = (route: OcrRouteDraft, step: number | null, field: string) => placed.fields[ocrRouteFieldKey(route.id, step, field)];

  return (
    <div className="grid min-w-0 gap-6">
      {OCR_ROUTE_ROLES.map((role) => {
        const routes = draft.routes.filter((route) => route.role === role);
        const roleProblems = placed.roles[role];
        return (
          <section key={role} aria-labelledby={`${id}-${role}`} className="grid min-w-0 gap-3">
            <h3 id={`${id}-${role}`} className="flex flex-wrap items-baseline gap-2">
              {ROLE_LABELS[role]} <code className="font-mono text-[12px] text-[var(--text-secondary)]">{role}</code>
            </h3>
            {roleProblems?.length ? <Alert tone="danger">{roleProblems.join(" ")}</Alert> : null}
            {routes.map((route) => {
              const routeKey = `${id}-${route.id}`;
              const tenantProblems = problemText(fieldProblems(route, null, "tenant"));
              const stepsProblems = fieldProblems(route, null, "steps");
              return (
                <fieldset key={route.id} className="grid min-w-0 gap-4 rounded-[8px] border border-[var(--border-default)] p-4" disabled={disabled}>
                  <legend className="px-1 font-ui text-[14px] font-bold text-[var(--text-primary)]">
                    {TIERS.find((tier) => tier.value === route.tier)?.label} tier · {route.tenant.trim() ? <>account <code className="font-mono">{route.tenant.trim()}</code></> : "every account"}
                  </legend>
                  <div className="grid min-w-0 gap-4 md:grid-cols-[auto_minmax(0,1fr)_auto] md:items-start">
                    <Choice id={`${routeKey}-tier`} label="Quality tier" options={TIERS} value={route.tier} onChange={(tier) => setRoute(route.id, (current) => ({ ...current, tier }))} problems={fieldProblems(route, null, "tier")} disabled={disabled} />
                    <FormField id={`${routeKey}-tenant`} label="Account override (optional)" helper="A user id: this route then serves only that account. Empty: every account." error={tenantProblems}>
                      <Input value={route.tenant} maxLength={128} autoComplete="off" spellCheck={false} placeholder="Every account" onChange={(event) => setRoute(route.id, (current) => ({ ...current, tenant: event.target.value }))} />
                    </FormField>
                    <Choice
                      id={`${routeKey}-mode`}
                      label="Strategy"
                      help={route.mode === "cascade" ? "The first step answers; the next runs when a check fails or the model refuses." : "Every step in the route reads at once and the answers are combined."}
                      options={MODES}
                      value={route.mode}
                      onChange={(mode) => setRoute(route.id, (current) => ({ ...current, mode }))}
                      problems={fieldProblems(route, null, "mode")}
                      disabled={disabled}
                    />
                  </div>
                  <ol className="grid min-w-0 gap-3" aria-label={`Steps of the ${route.tier} ${role} route`}>
                    {route.steps.map((step, index) => {
                      const stepKey = `${routeKey}-${step.id}`;
                      const problems = (field: string) => problemText(fieldProblems(route, index, field));
                      const model = known.get(step.model);
                      const name = `step ${index + 1}`;
                      return (
                        <li key={step.id} className="grid min-w-0 gap-4 rounded-[8px] border border-[var(--border-default)] bg-[var(--bg-elevated)] p-3">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <span className="font-ui text-[13px] font-bold text-[var(--text-primary)]">Step {index + 1}{step.runs === "shadow" ? " (shadow)" : ""}</span>
                            <span className="flex gap-1">
                              <Button type="button" size="icon" variant="ghost" aria-label={`Move ${name} up`} disabled={disabled || index === 0} onClick={() => setRoute(route.id, (current) => ({ ...current, steps: ocrMoved(current.steps, index, -1) }), true)}><ArrowUp aria-hidden="true" /></Button>
                              <Button type="button" size="icon" variant="ghost" aria-label={`Move ${name} down`} disabled={disabled || index === route.steps.length - 1} onClick={() => setRoute(route.id, (current) => ({ ...current, steps: ocrMoved(current.steps, index, 1) }), true)}><ArrowDown aria-hidden="true" /></Button>
                              <Button type="button" size="icon" variant="ghost" aria-label={`Remove ${name}`} disabled={disabled} onClick={() => setRoute(route.id, (current) => ({ ...current, steps: current.steps.filter((item) => item.id !== step.id) }), true)}><X aria-hidden="true" /></Button>
                            </span>
                          </div>
                          <div className="grid min-w-0 gap-4 md:grid-cols-2">
                            <PremiumSelect
                              id={`${stepKey}-model`}
                              label="Model"
                              value={step.model}
                              onChange={(value) => setStep(route.id, step.id, { model: value })}
                              options={modelOptions(step.model)}
                              placeholder="Choose a registered model"
                              disabled={disabled}
                              searchable="auto"
                              error={problems("model")}
                            />
                            <div className="grid min-w-0 gap-4 sm:grid-cols-[auto_minmax(0,1fr)] sm:items-start">
                              <Choice id={`${stepKey}-runs`} label="Runs" options={RUNS} value={step.runs} onChange={(runs) => setStep(route.id, step.id, { runs, sample_rate: runs === "shadow" && !step.sample_rate ? "0.05" : step.sample_rate })} disabled={disabled} />
                              {step.runs === "shadow" ? (
                                <FormField id={`${stepKey}-sample`} label="Share of requests" helper="Above 0, up to 1. Scored, never returned." error={problems("shadow")}>
                                  <Input type="number" inputMode="decimal" min={0} max={1} step="any" value={step.sample_rate} onChange={(event) => setStep(route.id, step.id, { sample_rate: event.target.value })} />
                                </FormField>
                              ) : null}
                            </div>
                            <Choice id={`${stepKey}-effort`} label="Effort" options={EFFORTS} value={step.effort} onChange={(effort) => setStep(route.id, step.id, { effort })} problems={fieldProblems(route, index, "effort")} disabled={disabled} />
                            <Choice id={`${stepKey}-thinking`} label="Thinking" options={THINKING} value={step.thinking} onChange={(thinking) => setStep(route.id, step.id, { thinking })} problems={fieldProblems(route, index, "thinking")} disabled={disabled} />
                            <FormField id={`${stepKey}-tokens`} label="Max output tokens" helper={model ? `Up to ${model.max_output_tokens.toLocaleString("en")} for this model.` : undefined} error={problems("max_output_tokens")}>
                              <Input type="number" inputMode="numeric" min={1} step={1} value={step.max_output_tokens} onChange={(event) => setStep(route.id, step.id, { max_output_tokens: event.target.value })} />
                            </FormField>
                            <FormField id={`${stepKey}-edge`} label="Image long edge (px)" helper={`64 to ${model ? model.max_image_long_edge : 8192}: pages are scaled to this before the model reads them.`} error={problems("image_long_edge")}>
                              <Input type="number" inputMode="numeric" min={64} max={8192} step={1} value={step.image_long_edge} onChange={(event) => setStep(route.id, step.id, { image_long_edge: event.target.value })} />
                            </FormField>
                            <FormField id={`${stepKey}-tile`} label="Tile below text height (px, optional)" helper={`4 to 64. Transcription cuts a page into tiles when its letters are shorter than this. Empty: ${OCR_DEFAULT_TILE_MIN_TEXT_HEIGHT_PX}.`} error={problems("tile_min_text_height_px")}>
                              <Input type="number" inputMode="decimal" min={4} max={64} step="any" placeholder={`${OCR_DEFAULT_TILE_MIN_TEXT_HEIGHT_PX} (default)`} value={step.tile_min_text_height_px} onChange={(event) => setStep(route.id, step.id, { tile_min_text_height_px: event.target.value })} />
                            </FormField>
                            <FormField id={`${stepKey}-prompt`} label="Prompt version" helper="1 to 128 characters." error={problems("prompt_version")}>
                              <Input value={step.prompt_version} maxLength={128} autoComplete="off" spellCheck={false} className="font-mono" onChange={(event) => setStep(route.id, step.id, { prompt_version: event.target.value })} />
                            </FormField>
                          </div>
                        </li>
                      );
                    })}
                  </ol>
                  {stepsProblems?.length ? <p className="text-help font-semibold text-[var(--text-danger)]">{stepsProblems.join(" ")}</p> : null}
                  <div className="flex flex-wrap gap-2">
                    <Button type="button" variant="secondary" disabled={disabled} onClick={() => setRoute(route.id, (current) => ({ ...current, steps: [...current.steps, ocrNewStep(current.steps.at(-1), role)] }), true)}><Plus aria-hidden="true" />Add a step</Button>
                    <Button type="button" variant="ghost" disabled={disabled} onClick={() => setRoutes(draft.routes.filter((item) => item.id !== route.id), true)}>Remove this route</Button>
                  </div>
                </fieldset>
              );
            })}
            <div>
              <Button type="button" variant="ghost" disabled={disabled} onClick={() => setRoutes([...draft.routes, ocrNewRoute(draft, role)], true)}><Plus aria-hidden="true" />Add a {ROLE_LABELS[role].toLowerCase()} route</Button>
            </div>
          </section>
        );
      })}
    </div>
  );
}
