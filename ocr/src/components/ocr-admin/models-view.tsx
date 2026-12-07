"use client";

import * as React from "react";
import { useRouter } from "next/navigation";

import { Facts, SafeTable } from "@/components/platform-admin/facts";
import styles from "@/components/customer-360-admin/workspace.module.css";
import employees from "@/components/admin-console/employees/employees.module.css";
import { Alert } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { FormField } from "@/components/ui/form-field";
import { Input } from "@/components/ui/input";
import { OperationFeedback, type OperationFeedbackState } from "@/components/ui/operation-feedback";
import { PageDataFailure, PageDataSkeleton, usePageData } from "@/components/ui/page-data";
import { PageHeader } from "@/components/ui/page-header";
import { PendingAction } from "@/components/ui/pending-action";
import { PremiumSelect, type PremiumSelectOption } from "@/components/ui/premium-select";
import { Segmented } from "@/components/ui/segmented";
import { Textarea } from "@/components/ui/textarea";
import { ocrModelsPage, type OcrAiModel, type OcrAiModels } from "@/lib/page-data/ocr-admin";

import { saveOcrModels, type OcrAdminOutcome } from "./admin-writes";
import {
  OCR_DEFAULT_PAGE_BUDGET_USD,
  OCR_THINKING_EFFORTS,
  ocrModelBodyOf,
  ocrModelDraftOf,
  ocrNewModelDraft,
  ocrPageBudgetUsd,
  ocrPriceLine,
  ocrProbeLabel,
  ocrUsd,
  type OcrModelDraft,
  type OcrModelProblem,
  type OcrThinkingEffort,
  type OcrThinkingOff,
} from "./model-draft";
import { OcrAdminTabs } from "./ocr-admin-tabs";
import { OcrSwitchedOff } from "./ocr-switched-off";

/** The switch's value for Off. */
const OFF = "off";
/** While a model waits for its test call the page reads again this often. */
const TEST_POLL_MS = 5_000;

const THINKING: Array<{ value: OcrThinkingOff; label: string }> = [
  { value: "disabled", label: "Turned off (disabled)" },
  { value: "between_tools", label: "Turned off (between tools)" },
  { value: "never", label: "Always on" },
];
const EFFORT_LABELS: Record<OcrThinkingEffort, string> = { low: "Low", medium: "Medium", high: "High", xhigh: "Extra high", max: "Max" };

type Send = (body: Record<string, unknown> & { action: string }) => Promise<OcrAdminOutcome>;

/**
 * One request key per intent: a retry of the same command after an
 * uncertain outcome replays the recorded change instead of making another.
 */
function useSender(): Send {
  const intent = React.useRef<{ signature: string; key: string } | null>(null);
  return React.useCallback(async (body) => {
    const signature = JSON.stringify(body);
    if (intent.current?.signature !== signature) intent.current = { signature, key: crypto.randomUUID() };
    const outcome = await saveOcrModels({ ...body, idempotencyKey: intent.current.key });
    if (outcome.ok || outcome.status === 400 || outcome.status === 409) intent.current = null;
    return outcome;
  }, []);
}

function failure(outcome: Exclude<OcrAdminOutcome, { ok: true }>): OperationFeedbackState {
  const uncertain = outcome.status === 0 || outcome.status >= 500;
  return { tone: "error", title: uncertain ? "Outcome unknown" : "Not saved", message: uncertain ? "Retry to send the same change, or reload to see whether it was saved." : outcome.message };
}

/**
 * `/admin/operations/ocr/models`: the AI model switch (QF-6400). OCR runs
 * on the model chosen here, or is Off; the registry of models (ids,
 * prices, how each turns thinking off) is edited here too, and each model
 * is used only after one tiny real test call passes. Nothing about which
 * model runs is fixed in code.
 */
export function OcrModelsView({ refreshKey }: { refreshKey: string }) {
  const router = useRouter();
  const result = usePageData((signal) => ocrModelsPage({ signal }), "ocr-models", refreshKey, "admin");
  const testing = result.status === "ready" && result.data?.testing === true;
  React.useEffect(() => {
    if (!testing) return;
    const timer = window.setInterval(() => router.refresh(), TEST_POLL_MS);
    return () => window.clearInterval(timer);
  }, [testing, router]);
  if (result.status === "loading") return <PageDataSkeleton metrics={3} rows={6} label="Loading OCR AI models" />;
  if (result.status === "error") return <PageDataFailure error={result.error} retry={result.retry} what="OCR AI models" />;
  const data = result.data;
  if (data === null) return <OcrSwitchedOff what="OCR AI models" />;
  return (
    <>
      <PageHeader title="Wellfriend OCR AI models" description="Which AI model OCR runs on, or Off, and the models it can use. Workers pick up a change within 30 seconds; jobs already running finish on the model they started with." className={styles.header} />
      <OcrAdminTabs current="/admin/operations/ocr/models" />
      <OcrModelSwitch key={`switch-${data.switch?.revision ?? 0}`} data={data} />
      <section className={styles.panel} aria-labelledby="ocr-models-registry">
        <h2 id="ocr-models-registry">Models</h2>
        <p>
          Estimated provider cost per page at {data.usage.inputTokensPerPage.toLocaleString("en-US")} input and {data.usage.outputTokensPerPage.toLocaleString("en-US")} output tokens per page
          {data.usage.measured ? ` (measured over ${data.usage.pages.toLocaleString("en-US")} pages in the last ${data.usage.days} days)` : " (a reference page: nothing measured yet)"}.
          Customers pay the same credits on every model: a page past the first 15 brings in {data.revenue.creditsPerPage} credits, at least {ocrUsd(data.revenue.usdPerPage)}.
        </p>
        <SafeTable
          columns={["Model", "Model id", "Status", "Prices", "Cost per page", "Credits over cost"]}
          rows={data.models.map((model) => [
            `${model.displayName}${model.active ? " (OCR runs on it)" : ""}${model.enabled ? "" : " (disabled)"}`,
            model.providerModel,
            ocrProbeLabel(model),
            model.priceTiers.map(ocrPriceLine).join("; "),
            ocrUsd(model.pageCostUsd),
            model.marginTimes > 0 ? `${model.marginTimes.toFixed(1)}×` : "—",
          ])}
        />
        {data.models.some((model) => model.worstCallUsd > ocrPageBudgetUsd(model)) ? (
          <Alert tone="danger">A model's AI budget per page is below what one reading call can cost on it, so every page on that model would stop at the budget (not charged). Raise its budget before switching OCR to it.</Alert>
        ) : null}
        {data.models.some((model) => model.pageCostUsd > ocrPageBudgetUsd(model) / 2) ? (
          <Alert tone="warning">A model's estimated cost per page is more than half its AI budget per page; pages that need more tokens than usual stop at the budget and are not charged. Raise the model's budget before switching OCR to it.</Alert>
        ) : null}
        {data.models.some((model) => model.marginTimes > 0 && model.marginTimes < 1) ? (
          <Alert tone="warning">A model costs more per page than the credits a page brings in. Switching OCR to it loses money on every page; credits do not change with the model.</Alert>
        ) : null}
      </section>
      {data.models.map((model) => <OcrModelPanel key={`${model.id}-${model.updatedAt}-${model.probeStatus}`} model={model} />)}
      <OcrModelForm key="new" model={null} />
    </>
  );
}

/** The switch: Off, or any enabled and tested model, with the reason kept in the audit log. */
function OcrModelSwitch({ data }: { data: OcrAiModels }) {
  const router = useRouter(), id = React.useId(), send = useSender();
  const current = data.switch?.modelId ?? OFF;
  const [choice, setChoice] = React.useState<string>(current);
  const [reason, setReason] = React.useState("");
  const [pending, setPending] = React.useState(false);
  const [feedback, setFeedback] = React.useState<OperationFeedbackState | null>(null);
  const active = data.models.find((model) => model.id === current);
  const options: PremiumSelectOption[] = [
    { value: OFF, label: "Off", description: "New OCR jobs are refused with a plain message; nothing is charged." },
    ...data.models.map((model) => ({
      value: model.id,
      label: model.displayName,
      description: model.selectable ? `${model.providerModel} · about ${ocrUsd(model.pageCostUsd)} a page` : `${model.providerModel} · ${model.enabled ? ocrProbeLabel(model) : "Disabled"}`,
      disabled: !model.selectable,
    })),
  ];
  async function submit() {
    const trimmed = reason.trim();
    if (trimmed.length < 10 || trimmed.length > 2000) { setFeedback({ tone: "error", title: "Not switched", message: "Say why in 10 to 2,000 characters; the reason is kept in the audit log." }); return; }
    if (!data.switch) { setFeedback({ tone: "error", title: "Not switched", message: "The switch is not set up on this server." }); return; }
    setPending(true); setFeedback(null);
    const outcome = await send({ action: "switch", feature: "ocr", modelId: choice === OFF ? null : choice, expectedRevision: data.switch.revision, reason: trimmed });
    setPending(false);
    if (!outcome.ok) { setFeedback(failure(outcome)); return; }
    setFeedback({ tone: "success", title: choice === OFF ? "OCR is switched off" : "OCR switched", message: "Workers pick it up within 30 seconds. Jobs already running finish on the model they started with." });
    router.refresh();
  }
  return (
    <form className={`${employees.form} ${styles.panel}`} aria-labelledby={`${id}-title`} onSubmit={(event) => { event.preventDefault(); void submit(); }}>
      <h2 id={`${id}-title`}>OCR runs on</h2>
      <Facts source={{
        "Now": data.off ? "Off" : active ? `${active.displayName} (${active.providerModel})` : "—",
        "Switched by": data.switch?.updatedBy ?? "—",
        "Switched": data.switch?.updatedAt ?? "—",
        "Reason": data.switch?.reason ?? "—",
      }} />
      {data.savedRouteTable ? <Alert tone="warning">A saved route table (Model routes) decides the models while it is saved. Return to the built-in routes there to let this switch decide; Off still refuses new jobs.</Alert> : null}
      <fieldset disabled={pending} className={employees.form}>
        <PremiumSelect id={`${id}-model`} label="Model" value={choice} onChange={setChoice} options={options} helperText="Only enabled models whose test call passed can be chosen." />
        <FormField id={`${id}-reason`} label="Reason for the change" helper="10 to 2,000 characters, kept in the admin audit log.">
          <Textarea id={`${id}-reason`} name="reason" value={reason} onChange={(event) => setReason(event.target.value)} minLength={10} maxLength={2000} />
        </FormField>
      </fieldset>
      <div className={employees.decisions}>
        <PendingAction pending={pending} pendingLabel="Switching">
          <Button type="submit" variant={choice === OFF ? "danger" : "primary"} disabled={pending || choice === current}>{choice === OFF ? "Switch OCR off" : "Switch OCR to this model"}</Button>
        </PendingAction>
      </div>
      <OperationFeedback state={feedback} />
    </form>
  );
}

/** One model: its settings, its test call, and its commands. */
function OcrModelPanel({ model }: { model: OcrAiModel }) {
  const router = useRouter(), send = useSender();
  const [editing, setEditing] = React.useState(false);
  const [pending, setPending] = React.useState<"test" | "enable" | null>(null);
  const [feedback, setFeedback] = React.useState<OperationFeedbackState | null>(null);
  async function command(action: "test" | "enable" | "disable", reason?: string) {
    setPending(action === "test" ? "test" : "enable"); setFeedback(null);
    const outcome = await send({ action, id: model.id, ...(reason ? { reason } : {}) });
    setPending(null);
    if (!outcome.ok) { setFeedback(failure(outcome)); return; }
    setFeedback({ tone: "success", title: action === "test" ? "Test call requested" : action === "enable" ? "Enabled" : "Disabled", message: action === "test" ? "An OCR worker makes one tiny call within a few seconds; this page shows the result." : "Saved." });
    router.refresh();
  }
  if (editing) return <OcrModelForm model={model} onDone={() => setEditing(false)} />;
  return (
    <section className={styles.panel} aria-label={`Model ${model.displayName}`}>
      <h2>{model.displayName}</h2>
      <Facts source={{
        "Model id": model.providerModel,
        "Test call": ocrProbeLabel(model),
        "Tested": model.probedAt ?? "—",
        "Enabled": model.enabled ? "Yes" : "No",
        "OCR runs on it": model.active ? "Yes" : "No",
        "Thinking off": `${THINKING.find((item) => item.value === model.thinkingOff)?.label ?? model.thinkingOff}, up to ${EFFORT_LABELS[model.thinkingOffMaxEffort]} effort`,
        "Longest answer": `${model.maxOutputTokens.toLocaleString("en-US")} tokens`,
        "Prices": model.priceTiers.map(ocrPriceLine).join("; "),
        "Batch price": `${model.batchPercent}%`,
        "AI budget per page": model.pageBudgetMicroUsd === null ? `${ocrUsd(OCR_DEFAULT_PAGE_BUDGET_USD)} (the worker's default)` : ocrUsd(ocrPageBudgetUsd(model)),
        "Changed by": model.updatedBy,
        "Changed": model.updatedAt,
      }} />
      {model.probeStatus === "failed" ? <Alert tone="danger">The test call failed, so OCR cannot use this model. Check the model id and how it turns thinking off, then test again.</Alert> : null}
      <div className={employees.decisions}>
        <PendingAction pending={pending === "test"} pendingLabel="Requesting a test call">
          <Button type="button" variant="secondary" disabled={pending !== null || model.probeStatus === "testing"} onClick={() => void command("test")}>Test now</Button>
        </PendingAction>
        <PendingAction pending={pending === "enable"} pendingLabel={model.enabled ? "Disabling" : "Enabling"}>
          <Button type="button" variant={model.enabled ? "ghost" : "secondary"} disabled={pending !== null || model.active} onClick={() => void command(model.enabled ? "disable" : "enable", model.enabled ? "Disabled from the AI models page." : "Enabled from the AI models page.")}>{model.enabled ? "Disable" : "Enable"}</Button>
        </PendingAction>
        <Button type="button" variant="ghost" disabled={pending !== null} onClick={() => setEditing(true)}>Edit</Button>
      </div>
      {model.active ? <p>OCR runs on this model, so it cannot be disabled; switch OCR to another model or Off first.</p> : null}
      <OperationFeedback state={feedback} />
    </section>
  );
}

/** Add a model (by its provider id), or edit one. The server tests it before OCR can use it. */
function OcrModelForm({ model, onDone }: { model: OcrAiModel | null; onDone?: () => void }) {
  const router = useRouter(), id = React.useId(), send = useSender();
  const adding = model === null;
  const [draft, setDraft] = React.useState<OcrModelDraft>(() => (model ? ocrModelDraftOf(model) : ocrNewModelDraft()));
  const [reason, setReason] = React.useState("");
  const [problems, setProblems] = React.useState<OcrModelProblem[]>([]);
  const [pending, setPending] = React.useState(false);
  const [feedback, setFeedback] = React.useState<OperationFeedbackState | null>(null);
  const problem = (field: string) => problems.filter((item) => item.field === field).map((item) => item.text).join(" ") || undefined;
  const set = <K extends keyof OcrModelDraft>(key: K, value: OcrModelDraft[K]) => setDraft((current) => ({ ...current, [key]: value }));
  const setBand = (index: number, key: keyof OcrModelDraft["bands"][number], value: string) =>
    setDraft((current) => ({ ...current, bands: current.bands.map((item, at) => (at === index ? { ...item, [key]: value } : item)) }));

  async function submit() {
    const built = ocrModelBodyOf(draft, adding);
    const trimmed = reason.trim();
    const found = [...built.problems];
    if (trimmed.length < 10 || trimmed.length > 2000) found.push({ field: "reason", text: "Say why in 10 to 2,000 characters; the reason is kept in the audit log." });
    setProblems(found);
    if (found.length) { setFeedback({ tone: "error", title: "Not saved", message: `${found.length} problem${found.length === 1 ? "" : "s"} to fix before saving.` }); return; }
    setPending(true); setFeedback(null);
    const outcome = await send(adding
      ? { action: "add", providerModel: built.providerModel, model: built.model, reason: trimmed }
      : { action: "update", id: model.id, expectedUpdatedAt: model.updatedAt, model: built.model, reason: trimmed });
    setPending(false);
    if (!outcome.ok) { setFeedback(failure(outcome)); return; }
    const retest = adding || outcome.value.retest === true;
    setFeedback({ tone: "success", title: adding ? "Model added" : "Model saved", message: retest ? "An OCR worker now makes one tiny test call; OCR can use the model once it passes." : "Saved." });
    if (adding) { setDraft(ocrNewModelDraft()); setReason(""); }
    router.refresh();
    onDone?.();
  }

  const prefix = `${id}-model`;
  return (
    <form className={`${employees.form} ${styles.panel}`} aria-labelledby={`${prefix}-title`} onSubmit={(event) => { event.preventDefault(); void submit(); }}>
      <h2 id={`${prefix}-title`}>{adding ? "Add a model" : `Edit ${model.displayName}`}</h2>
      <p>{adding
        ? "Give the provider's model id and its published prices. The model is used only after an OCR worker's tiny test call passes; prompts, page splitting, output and credits stay the same on every model."
        : "Changing how the model turns thinking off, its longest answer or its image size tests it again. Prices change the cost records only; customers pay the same credits."}</p>
      <fieldset disabled={pending} className={employees.form}>
        {adding ? (
          <FormField id={`${prefix}-id`} label="Provider model id" error={problem("providerModel")} helper="Exactly as the provider names it; it cannot be changed later.">
            <Input id={`${prefix}-id`} value={draft.providerModel} onChange={(event) => set("providerModel", event.target.value)} autoComplete="off" spellCheck={false} />
          </FormField>
        ) : null}
        <FormField id={`${prefix}-name`} label="Display name" error={problem("displayName")}>
          <Input id={`${prefix}-name`} value={draft.displayName} onChange={(event) => set("displayName", event.target.value)} maxLength={80} />
        </FormField>
        <div className={employees.check}>
          <Checkbox id={`${prefix}-enabled`} checked={draft.enabled} onCheckedChange={(checked) => set("enabled", checked === true)} disabled={model?.active === true} />
          <label htmlFor={`${prefix}-enabled`}>Enabled: OCR can be switched to it once its test call passed</label>
        </div>
        <div>
          <span className="wf-field-label" id={`${prefix}-thinking-label`}>Thinking off</span>
          <Segmented<OcrThinkingOff> semantics="radio" ariaLabel="How the model turns thinking off" idBase={`${prefix}-thinking`} options={THINKING} value={draft.thinkingOff} onChange={(value) => set("thinkingOff", value)} />
          <p>How the provider turns this model's thinking off for the copying steps. A model whose thinking is always on runs them with light thinking instead.</p>
        </div>
        <PremiumSelect id={`${prefix}-effort`} label="Thinking can be off up to effort" value={draft.thinkingOffMaxEffort} onChange={(value) => set("thinkingOffMaxEffort", value as OcrThinkingEffort)} options={OCR_THINKING_EFFORTS.map((value) => ({ value, label: EFFORT_LABELS[value] }))} />
        <FormField id={`${prefix}-max-output`} label="Longest answer (tokens)" error={problem("maxOutputTokens")}>
          <Input id={`${prefix}-max-output`} inputMode="numeric" value={draft.maxOutputTokens} onChange={(event) => set("maxOutputTokens", event.target.value)} />
        </FormField>
        <FormField id={`${prefix}-image`} label="Largest image edge (pixels)" error={problem("maxImageLongEdge")}>
          <Input id={`${prefix}-image`} inputMode="numeric" value={draft.maxImageLongEdge} onChange={(event) => set("maxImageLongEdge", event.target.value)} />
        </FormField>
        <FormField id={`${prefix}-context`} label="Context window (tokens)" error={problem("contextTokens")}>
          <Input id={`${prefix}-context`} inputMode="numeric" value={draft.contextTokens} onChange={(event) => set("contextTokens", event.target.value)} />
        </FormField>
        <FormField id={`${prefix}-batch`} label="Batch price (% of the normal price)" error={problem("batchPercent")}>
          <Input id={`${prefix}-batch`} inputMode="numeric" value={draft.batchPercent} onChange={(event) => set("batchPercent", event.target.value)} />
        </FormField>
        <FormField id={`${prefix}-budget`} label="AI budget per page (US dollars)" error={problem("pageBudgetUsd")} helper={`Empty: the worker's default (${ocrUsd(OCR_DEFAULT_PAGE_BUDGET_USD)} unless the server sets another). A page that needs more stops and is not charged.`}>
          <Input id={`${prefix}-budget`} inputMode="decimal" value={draft.pageBudgetUsd} onChange={(event) => set("pageBudgetUsd", event.target.value)} />
        </FormField>
        <fieldset className={employees.form}>
          <legend className="wf-field-label">Prices in US dollars per million tokens</legend>
          {problem("bands") ? <p role="alert">{problem("bands")}</p> : null}
          {draft.bands.map((item, index) => {
            const last = index === draft.bands.length - 1;
            const field = (key: keyof typeof item, label: string) => (
              <FormField id={`${prefix}-band-${index}-${key}`} label={label} error={problem(`bands.${index}.${key}`)}>
                <Input id={`${prefix}-band-${index}-${key}`} inputMode="decimal" value={item[key]} onChange={(event) => setBand(index, key, event.target.value)} disabled={last && key === "upToPromptTokens"} />
              </FormField>
            );
            return (
              <div key={index} className={employees.confirm}>
                <h3>{draft.bands.length > 1 ? `Band ${index + 1}${last ? " (larger prompts)" : ""}` : "All prompts"}</h3>
                {last ? null : field("upToPromptTokens", "Up to this many prompt tokens")}
                {field("input", "Input")}
                {field("output", "Output")}
                {field("cacheRead", "Cache read")}
                {field("cacheWrite", "Cache write")}
              </div>
            );
          })}
          <div className={employees.decisions}>
            <Button type="button" variant="ghost" disabled={draft.bands.length >= 4} onClick={() => set("bands", [{ upToPromptTokens: "", input: "", output: "", cacheRead: "", cacheWrite: "" }, ...draft.bands])}>Add a price band for smaller prompts</Button>
            {draft.bands.length > 1 ? <Button type="button" variant="ghost" onClick={() => set("bands", draft.bands.slice(1))}>Remove the first band</Button> : null}
          </div>
        </fieldset>
        <FormField id={`${prefix}-reason`} label="Reason for the change" error={problem("reason")} helper="10 to 2,000 characters, kept in the admin audit log.">
          <Textarea id={`${prefix}-reason`} name="reason" value={reason} onChange={(event) => setReason(event.target.value)} minLength={10} maxLength={2000} />
        </FormField>
      </fieldset>
      <div className={employees.decisions}>
        <PendingAction pending={pending} pendingLabel={adding ? "Adding the model" : "Saving the model"}>
          <Button type="submit" disabled={pending}>{adding ? "Add and test" : "Save"}</Button>
        </PendingAction>
        {onDone ? <Button type="button" variant="ghost" disabled={pending} onClick={onDone}>Cancel</Button> : null}
      </div>
      <OperationFeedback state={feedback} />
    </form>
  );
}
