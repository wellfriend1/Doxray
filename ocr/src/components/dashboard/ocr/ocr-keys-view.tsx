"use client";

import { KeyRound, Plus } from "lucide-react";

import { OcrKeySnippets } from "@/components/dashboard/ocr/ocr-key-snippets";
import { OcrSecretReveal } from "@/components/dashboard/ocr/ocr-secret-reveal";
import { OcrReadFailure, OcrUnavailable } from "@/components/dashboard/ocr/ocr-states";
import { OCR_KEY_SCOPES, useOcrKeys, type OcrKeysController } from "@/components/dashboard/ocr/use-ocr-keys";
import { EmptyState, WorkPanel } from "@/components/dashboard/primitives";
import { SectionContentSkeleton, SectionPageSection } from "@/components/dashboard/section-page";
import { Alert } from "@/components/ui/alert";
import { AlertDialog, AlertDialogActionButton, AlertDialogCancelButton, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { FormField } from "@/components/ui/form-field";
import { Input } from "@/components/ui/input";
import { LocalDateTime } from "@/components/ui/local-date-time";
import { usePageData } from "@/components/ui/page-data";
import { PendingAction } from "@/components/ui/pending-action";
import { ResponsiveDataSurface } from "@/components/ui/responsive-data-surface";
import { Segmented } from "@/components/ui/segmented";
import { listOcrKeys, type OcrApiKey } from "@/lib/ocr/api";
import { isOcrUnavailable } from "@/lib/ocr/errors";

async function keysRead(signal: AbortSignal): Promise<{ keys: OcrApiKey[] } | { unavailable: true }> {
  try {
    return { keys: (await listOcrKeys({ signal })).data };
  } catch (error) {
    if (isOcrUnavailable(error)) return { unavailable: true };
    throw error;
  }
}

function CreateKey({ control }: { control: OcrKeysController }) {
  return (
    <WorkPanel title="Create a key">
      <form onSubmit={(event) => void control.create(event)} className="grid min-w-0 gap-4">
        <div className="grid min-w-0 gap-4 sm:grid-cols-2">
          <FormField id="ocr-key-name" label="Name" helper="Where the key is used, such as “Invoices server”.">
            <Input value={control.name} onChange={(event) => control.setName(event.target.value)} maxLength={80} autoComplete="off" />
          </FormField>
          <div className="grid min-w-0 content-start gap-1.5">
            <span className="wf-field-label">Mode</span>
            <Segmented<"live" | "test">
              semantics="radio"
              ariaLabel="Key mode"
              ariaDescribedBy="ocr-key-mode-help"
              options={[{ value: "live", label: "Live" }, { value: "test", label: "Test" }]}
              value={control.mode}
              onChange={control.setMode}
            />
            <p id="ocr-key-mode-help" className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">
              {control.mode === "live" ? "Live keys process documents and use your API pages." : "Test keys return a fixed sample result and never use pages."}
            </p>
          </div>
        </div>
        <fieldset className="grid min-w-0 gap-1">
          <legend className="wf-field-label mb-1.5">Permissions</legend>
          <div className="grid min-w-0 gap-1 sm:grid-cols-2">
            {OCR_KEY_SCOPES.map((scope) => (
              <label key={scope.value} className="flex min-h-11 min-w-0 cursor-pointer items-center gap-2 rounded-[var(--wf-control-radius)] pr-2 hover:bg-[var(--bg-hover)]">
                <Checkbox checked={control.scopes.includes(scope.value)} onCheckedChange={(checked) => control.toggleScope(scope.value, checked === true)} />
                <span className="font-ui text-[14px] font-semibold text-[var(--text-primary)]">{scope.label}</span>
              </label>
            ))}
          </div>
        </fieldset>
        <div>
          <PendingAction pending={control.pending === "create"} pendingLabel="Creating the key">
            <Button type="submit" disabled={control.pending !== null || control.scopes.length === 0}><Plus size={15} aria-hidden="true" /> Create key</Button>
          </PendingAction>
        </div>
      </form>
    </WorkPanel>
  );
}

function RevokeKey({ apiKey, control }: { apiKey: OcrApiKey; control: OcrKeysController }) {
  if (apiKey.revoked_at) return <span className="text-[var(--text-tertiary)]">—</span>;
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button type="button" size="sm" variant="secondary" disabled={control.pending !== null}>Revoke</Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Revoke “{apiKey.name}”?</AlertDialogTitle>
          <AlertDialogDescription>Requests with this key fail at once. This can&apos;t be undone; create a new key to replace it.</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancelButton>Keep key</AlertDialogCancelButton>
          <PendingAction pending={control.pending === apiKey.id} pendingLabel="Revoking the key">
            <AlertDialogActionButton onClick={() => void control.revoke(apiKey.id)}>Revoke key</AlertDialogActionButton>
          </PendingAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

function Keys({ initial }: { initial: OcrApiKey[] }) {
  const control = useOcrKeys(initial);
  return (
    <>
      {control.secret ? <OcrSecretReveal title={`Your new key “${control.secret.name}”`} label="API key" secret={control.secret.key} onDismiss={control.dismissSecret} /> : null}
      {control.error ? <Alert tone="danger">{control.error}</Alert> : null}
      <CreateKey control={control} />
      <WorkPanel title="Your keys" eyebrow={`${control.keys.filter((key) => !key.revoked_at).length} active`}>
        {control.keys.length ? (
          <ResponsiveDataSurface
            columns={["Name", "Key", "Mode", "Permissions", "Last used", "Created", "Status", "Action"]}
            rowLabels={control.keys.map((key) => key.name)}
            rows={control.keys.map((key) => [
              <span key="name" className="font-bold">{key.name}</span>,
              <code key="display" className="font-mono text-[12px]">{key.display}</code>,
              <span key="mode">{key.mode === "test" ? "Test" : "Live"}</span>,
              <span key="scopes" className="break-words font-mono text-[11px]">{key.scopes.join(", ")}</span>,
              key.last_used_at ? <LocalDateTime key="used" value={key.last_used_at} /> : <span key="used">Never</span>,
              <LocalDateTime key="created" value={key.created_at} />,
              key.revoked_at ? <Badge key="status" variant="neutral">Revoked</Badge> : <Badge key="status" variant="success">Active</Badge>,
              <RevokeKey key="action" apiKey={key} control={control} />,
            ])}
          />
        ) : (
          <EmptyState icon={KeyRound}>No keys yet. A key lets your own server call the OCR API; its jobs are billed in credits from your plan, like every tool.</EmptyState>
        )}
      </WorkPanel>
      <p className="font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
        Send the key as <code className="font-mono text-[var(--text-primary)]">Authorization: Bearer</code> to <code className="font-mono text-[var(--text-primary)]">/api/ocr/v1</code> from your server, never from a browser. Keys can&apos;t create or revoke other keys.
      </p>
      <OcrKeySnippets />
    </>
  );
}

/** `/dashboard/ocr/keys`: OCR API keys. */
export function OcrKeysView({ refreshKey }: { refreshKey: string }) {
  const result = usePageData(keysRead, "ocr-keys", refreshKey);
  return (
    <SectionPageSection title="API keys" description="Keys for calling Wellfriend OCR from your own systems. Each key is shown once, when it is created.">
      {result.status === "loading" ? (
        <SectionContentSkeleton heading={false} metrics={0} rows={4} label="Loading your keys" />
      ) : result.status === "error" ? (
        <OcrReadFailure error={result.error} retry={result.retry} what="your OCR API keys" />
      ) : "unavailable" in result.data ? (
        <OcrUnavailable />
      ) : (
        <Keys initial={result.data.keys} />
      )}
    </SectionPageSection>
  );
}
