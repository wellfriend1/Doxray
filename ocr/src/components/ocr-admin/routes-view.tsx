"use client";

import * as React from "react";
import { useRouter } from "next/navigation";

import { Facts, SafeTable } from "@/components/platform-admin/facts";
import styles from "@/components/customer-360-admin/workspace.module.css";
import employees from "@/components/admin-console/employees/employees.module.css";
import { Button } from "@/components/ui/button";
import { FormField } from "@/components/ui/form-field";
import { OperationFeedback, type OperationFeedbackState } from "@/components/ui/operation-feedback";
import { PageDataFailure, PageDataSkeleton, usePageData } from "@/components/ui/page-data";
import { OcrSwitchedOff } from "@/components/ocr-admin/ocr-switched-off";
import { PageHeader } from "@/components/ui/page-header";
import { PendingAction } from "@/components/ui/pending-action";
import { Segmented } from "@/components/ui/segmented";
import { Textarea } from "@/components/ui/textarea";
import { ocrRoutesPage, type OcrRoutes } from "@/lib/page-data/ocr-admin";

import { checkOcrRoutes, saveOcrRoutes } from "./admin-writes";
import { OcrAdminTabs } from "./ocr-admin-tabs";
import { ocrRouteConfigOf, ocrRouteProblemsByPlace, ocrRouteProblemsOf, ocrRoutesDraftOf, type OcrRouteProblem, type OcrRoutesDraft } from "./route-draft";
import { OcrRouteForm } from "./route-form";

/** The table as the editor shows it: two-space JSON. */
export function ocrRoutesText(config: unknown): string {
  return JSON.stringify(config, null, 2);
}

/** The editor's JSON, or why it is not JSON. */
export function parseOcrRoutesText(text: string): { ok: true; config: unknown } | { ok: false; problem: string } {
  try {
    const config: unknown = JSON.parse(text);
    if (!config || typeof config !== "object" || Array.isArray(config)) return { ok: false, problem: "The route table must be a JSON object: { \"version\": 1, \"routes\": [...] }." };
    return { ok: true, config };
  } catch (error) {
    return { ok: false, problem: `Not JSON: ${error instanceof Error ? error.message : "it could not be read"}.` };
  }
}

/**
 * `/admin/operations/ocr/routes`: the Wellfriend OCR model-route editor
 * (architecture §7.1). The routes are edited as a form by role, or as the
 * JSON the engine reads (Advanced); Check runs the server's validator
 * without saving, Save writes the table against the revision read (owner
 * gate, receipt, admin audit log), and the workers run it once their engine
 * accepts its models, or their built-in routes otherwise.
 */
export function OcrRoutesView({ refreshKey }: { refreshKey: string }) {
  const result = usePageData((signal) => ocrRoutesPage({ signal }), "ocr-routes", refreshKey, "admin");
  if (result.status === "loading") return <PageDataSkeleton metrics={3} rows={8} label="Loading OCR model routes" />;
  if (result.status === "error") return <PageDataFailure error={result.error} retry={result.retry} what="OCR model routes" />;
  const data = result.data;
  if (data === null) return <OcrSwitchedOff what="OCR model routing" />;
  const behind = data.workers.filter((worker) => worker.revision !== data.revision || worker.note);
  return (
    <>
      <PageHeader title="Wellfriend OCR model routes" description="Which model each OCR role runs, per quality tier. Workers read this table every 30 seconds; a table their engine refuses is never run." className={styles.header} />
      <OcrAdminTabs current="/admin/operations/ocr/routes" />
      <section className={styles.panel} aria-label="Routes in use">
        <h2>In use</h2>
        <Facts source={{
          "Revision": data.revision,
          "Source": data.source === "builtin" ? (data.builtin ? "Built-in routes on the model chosen under AI models" : "Built-in routes; OCR is switched off under AI models") : "Saved table",
          "Saved by": data.updated_by ?? "—",
          "Saved": data.updated_at ?? "—",
          "Reason": data.reason ?? "—",
        }} />
        {data.problems.length > 0 && (
          <div role="alert">
            <p>The saved table is not valid, so every worker runs its built-in routes:</p>
            <ul>{data.problems.map((problem) => <li key={problem}>{problem}</li>)}</ul>
          </div>
        )}
        <SafeTable columns={["Worker", "Running", "Note", "Reported"]} rows={data.workers.map((worker) => [worker.worker_id, worker.revision ?? "not reported", worker.note ?? "—", worker.reported_at])} />
        {behind.length > 0 && <p>{behind.length === 1 ? "One worker is" : `${behind.length} workers are`} not running revision {data.revision} yet; the note says why when a worker refused it.</p>}
      </section>
      <OcrRouteEditor key={data.revision} data={data} />
    </>
  );
}

type Pending = "check" | "save" | "reset" | null;
type View = "form" | "json";

const VIEWS: Array<{ value: View; label: string }> = [
  { value: "form", label: "Form" },
  { value: "json", label: "Advanced (JSON)" },
];

/**
 * The route editor: the routes as a form by role, or the whole table as JSON
 * (Advanced). Both edit one draft: switching views carries every change, and
 * a table the form cannot show stays in the JSON view. Check runs the
 * server's validator without saving and Save writes against the revision
 * read; each problem is shown at the field it names.
 */
function OcrRouteEditor({ data }: { data: OcrRoutes }) {
  const router = useRouter(), id = React.useId();
  const initial = React.useMemo(() => ocrRoutesDraftOf(data.config), [data.config]);
  const [view, setView] = React.useState<View>(initial.ok ? "form" : "json");
  const [draft, setDraft] = React.useState<OcrRoutesDraft>(() => (initial.ok ? initial.draft : { version: 1, routes: [] }));
  const [text, setText] = React.useState(() => ocrRoutesText(data.config));
  const [reason, setReason] = React.useState("");
  const [problems, setProblems] = React.useState<OcrRouteProblem[]>([]);
  const [pending, setPending] = React.useState<Pending>(null);
  const [feedback, setFeedback] = React.useState<OperationFeedbackState | null>(null);
  // One request key per intent: a retry of the same table and reason after an
  // uncertain outcome replays the recorded save instead of saving again.
  const intent = React.useRef<{ signature: string; key: string } | null>(null);
  const placed = ocrRouteProblemsByPlace(draft, view === "form" ? problems : []);
  const listed = view === "form" ? placed.general : problems.map((problem) => problem.text);
  const general = (texts: string[]): OcrRouteProblem[] => texts.map((problemText) => ({ text: problemText, place: null }));

  function keyFor(body: { config: unknown; reason: string }) {
    const signature = JSON.stringify({ ...body, expectedRevision: data.revision });
    if (intent.current?.signature !== signature) intent.current = { signature, key: crypto.randomUUID() };
    return intent.current.key;
  }

  function changeDraft(next: OcrRoutesDraft, structural: boolean) {
    setDraft(next);
    // A moved or removed step or route no longer matches the places the last check named.
    if (structural) setProblems([]);
  }

  function switchView(next: View) {
    if (next === view) return;
    if (next === "json") {
      setText(ocrRoutesText(ocrRouteConfigOf(draft).config));
      setView("json");
      return;
    }
    const parsed = parseOcrRoutesText(text);
    const form = parsed.ok ? ocrRoutesDraftOf(parsed.config) : parsed;
    if (!form.ok) { setProblems(general([form.problem])); return; }
    setDraft(form.draft);
    setProblems([]);
    setView("form");
  }

  /** The table to send, or the problems that stop it being sent. */
  function current(): { ok: true; config: unknown } | { ok: false; problems: OcrRouteProblem[] } {
    if (view === "json") {
      const parsed = parseOcrRoutesText(text);
      return parsed.ok ? parsed : { ok: false, problems: general([parsed.problem]) };
    }
    const built = ocrRouteConfigOf(draft);
    return built.problems.length ? { ok: false, problems: built.problems } : { ok: true, config: built.config };
  }

  function startFromBuiltin() {
    if (!data.builtin) return;
    const builtin = ocrRoutesDraftOf(data.builtin);
    if (builtin.ok) setDraft(builtin.draft);
    setText(ocrRoutesText(data.builtin));
    setProblems([]);
  }

  async function check() {
    const table = current();
    if (!table.ok) { setProblems(table.problems); setFeedback(null); return; }
    setPending("check"); setFeedback(null);
    const outcome = await checkOcrRoutes(table.config);
    setPending(null);
    if (!outcome.ok) { setProblems(ocrRouteProblemsOf(outcome.problems, outcome.places)); setFeedback({ tone: "error", title: "Not checked", message: outcome.message }); return; }
    const found = ocrRouteProblemsOf(outcome.value.problems, outcome.value.places);
    setProblems(found);
    setFeedback(outcome.value.valid === true
      ? { tone: "success", title: "The table is valid", message: "Each worker also checks its models before running it." }
      : { tone: "error", title: "The table is not valid", message: `${found.length} problem${found.length === 1 ? "" : "s"} to fix before saving.` });
  }

  async function save(builtIn: boolean) {
    const trimmed = reason.trim();
    if (trimmed.length < 10 || trimmed.length > 2000) { setFeedback({ tone: "error", title: "Not saved", message: "Say why in 10 to 2,000 characters; the reason is kept in the audit log." }); return; }
    let config: unknown = null;
    if (!builtIn) {
      const table = current();
      if (!table.ok) { setProblems(table.problems); return; }
      config = table.config;
    }
    const idempotencyKey = keyFor({ config, reason: trimmed });
    setPending(builtIn ? "reset" : "save"); setFeedback(null);
    const outcome = await saveOcrRoutes({ config, reason: trimmed, expectedRevision: data.revision, idempotencyKey });
    setPending(null);
    if (outcome.ok) {
      intent.current = null;
      setProblems([]);
      setFeedback({ tone: "success", title: builtIn ? "Back to the built-in routes" : "Routes saved", message: `Revision ${String(outcome.value.revision)}. Workers take it within 30 seconds.` });
      router.refresh();
      return;
    }
    if (outcome.status === 400) intent.current = null;
    setProblems(ocrRouteProblemsOf(outcome.problems, outcome.places));
    const uncertain = outcome.status === 0 || outcome.status >= 500;
    setFeedback({ tone: "error", title: uncertain ? "Outcome unknown" : "Not saved", message: uncertain ? "Retry to send the same change, or reload to see whether it was saved." : outcome.message });
  }

  const count = problems.length;
  return (
    <form className={`${employees.form} ${styles.panel}`} aria-labelledby={`${id}-title`} onSubmit={(event) => { event.preventDefault(); void save(false); }}>
      <h2 id={`${id}-title`}>Edit the routes</h2>
      <p>Each route names a role, a quality tier, an optional account override, a strategy (cascade or ensemble) and its steps in fallback order. Every role needs a standard-tier route for every account.</p>
      <Segmented<View> ariaLabel="Edit as" idBase={`${id}-view`} getPanelId={(value) => `${id}-${value}-panel`} options={VIEWS} value={view} onChange={switchView} />
      {count > 0 && view === "form" && listed.length < count ? <p role="status">{count} problem{count === 1 ? "" : "s"}: each is shown next to the field it names{listed.length ? "; the rest are listed below" : ""}.</p> : null}
      <fieldset disabled={pending !== null} className={employees.form}>
        {view === "form" ? (
          <div id={`${id}-form-panel`} role="tabpanel" aria-labelledby={`${id}-view-form-tab`}>
            <OcrRouteForm draft={draft} onChange={changeDraft} models={data.models ?? []} placed={placed} disabled={pending !== null} />
          </div>
        ) : (
          <div id={`${id}-json-panel`} role="tabpanel" aria-labelledby={`${id}-view-json-tab`}>
            <FormField id={`${id}-config`} label="Route table (JSON)" error={count ? `${count} problem${count === 1 ? "" : "s"}: see the list below.` : undefined}>
              <Textarea id={`${id}-config`} name="config" value={text} onChange={(event) => setText(event.target.value)} rows={24} spellCheck={false} autoComplete="off" className="min-h-[28rem] font-mono" aria-invalid={count > 0} aria-describedby={count ? `${id}-problems` : undefined} />
            </FormField>
          </div>
        )}
        {listed.length > 0 && (
          <ul id={`${id}-problems`} role="alert" aria-label="Problems in the route table">
            {listed.map((problem) => <li key={problem}><code>{problem}</code></li>)}
          </ul>
        )}
        <FormField id={`${id}-reason`} label="Reason for the change" helper="10 to 2,000 characters, kept in the admin audit log.">
          <Textarea id={`${id}-reason`} name="reason" value={reason} onChange={(event) => setReason(event.target.value)} minLength={10} maxLength={2000} />
        </FormField>
      </fieldset>
      <div className={employees.decisions}>
        <PendingAction pending={pending === "check"} pendingLabel="Checking the table">
          <Button type="button" variant="secondary" disabled={pending !== null} onClick={() => void check()}>Check</Button>
        </PendingAction>
        <PendingAction pending={pending === "save"} pendingLabel="Saving the routes">
          <Button type="submit" disabled={pending !== null}>Save routes</Button>
        </PendingAction>
        <Button type="button" variant="ghost" disabled={pending !== null || !data.builtin} onClick={startFromBuiltin}>Start from the built-in routes</Button>
        {data.source === "table" && (
          <PendingAction pending={pending === "reset"} pendingLabel="Returning to the built-in routes">
            <Button type="button" variant="danger" disabled={pending !== null} onClick={() => void save(true)}>Return to the built-in routes</Button>
          </PendingAction>
        )}
      </div>
      <OperationFeedback state={feedback} />
    </form>
  );
}
