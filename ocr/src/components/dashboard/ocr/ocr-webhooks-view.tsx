"use client";

import { Plus, Webhook } from "lucide-react";

import { OcrSecretReveal } from "@/components/dashboard/ocr/ocr-secret-reveal";
import { OcrReadFailure, OcrUnavailable } from "@/components/dashboard/ocr/ocr-states";
import { OCR_WEBHOOK_EVENTS, useOcrWebhooks, type OcrWebhooksController } from "@/components/dashboard/ocr/use-ocr-webhooks";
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
import { listOcrWebhooks, type OcrWebhookEndpoint } from "@/lib/ocr/api";
import { isOcrUnavailable } from "@/lib/ocr/errors";

async function webhooksRead(signal: AbortSignal): Promise<{ endpoints: OcrWebhookEndpoint[] } | { unavailable: true }> {
  try {
    return { endpoints: (await listOcrWebhooks({ signal })).data };
  } catch (error) {
    if (isOcrUnavailable(error)) return { unavailable: true };
    throw error;
  }
}

function CreateEndpoint({ control }: { control: OcrWebhooksController }) {
  const showUrlError = control.url.trim().length > 0 && !control.urlValid;
  return (
    <WorkPanel title="Add an endpoint">
      <form onSubmit={(event) => void control.create(event)} className="grid min-w-0 gap-4">
        <FormField id="ocr-webhook-url" label="Endpoint URL" helper="A public https address on port 443. Wellfriend posts signed events to it." error={showUrlError ? "Use an https:// address." : undefined}>
          <Input type="url" inputMode="url" value={control.url} onChange={(event) => control.setUrl(event.target.value)} placeholder="https://example.com/ocr-events" maxLength={2048} autoComplete="off" aria-invalid={showUrlError || undefined} />
        </FormField>
        <fieldset className="grid min-w-0 gap-1">
          <legend className="wf-field-label mb-1.5">Events</legend>
          {OCR_WEBHOOK_EVENTS.map((event) => (
            <label key={event.value} className="flex min-w-0 cursor-pointer items-start gap-1 rounded-[var(--wf-control-radius)] pr-2 hover:bg-[var(--bg-hover)]">
              <Checkbox checked={control.events.includes(event.value)} onCheckedChange={(checked) => control.toggleEvent(event.value, checked === true)} aria-describedby={`ocr-event-${event.value}`} />
              <span className="grid min-w-0 gap-0.5 pt-2">
                <span className="font-ui text-[13px] font-bold text-[var(--text-primary)]">{event.label} <code className="font-mono text-[11px] font-medium text-[var(--text-secondary)]">{event.value}</code></span>
                <span id={`ocr-event-${event.value}`} className="font-ui text-[12px] font-medium leading-4 text-[var(--text-secondary)]">{event.description}</span>
              </span>
            </label>
          ))}
        </fieldset>
        <div>
          <PendingAction pending={control.pending === "create"} pendingLabel="Adding the endpoint">
            <Button type="submit" disabled={control.pending !== null || !control.urlValid || control.events.length === 0}><Plus size={15} aria-hidden="true" /> Add endpoint</Button>
          </PendingAction>
        </div>
      </form>
    </WorkPanel>
  );
}

function DeleteEndpoint({ endpoint, control }: { endpoint: OcrWebhookEndpoint; control: OcrWebhooksController }) {
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button type="button" size="sm" variant="secondary" disabled={control.pending !== null}>Delete</Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Delete this endpoint?</AlertDialogTitle>
          <AlertDialogDescription>No further events are sent to {endpoint.url}. This can&apos;t be undone.</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancelButton>Keep endpoint</AlertDialogCancelButton>
          <PendingAction pending={control.pending === endpoint.id} pendingLabel="Deleting the endpoint">
            <AlertDialogActionButton onClick={() => void control.remove(endpoint.id)}>Delete endpoint</AlertDialogActionButton>
          </PendingAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

function Endpoints({ initial }: { initial: OcrWebhookEndpoint[] }) {
  const control = useOcrWebhooks(initial);
  return (
    <>
      {control.secret ? <OcrSecretReveal title={`Signing secret for ${control.secret.url}`} label="signing secret" secret={control.secret.secret} onDismiss={control.dismissSecret} /> : null}
      {control.error ? <Alert tone="danger">{control.error}</Alert> : null}
      <CreateEndpoint control={control} />
      <WorkPanel title="Your endpoints" eyebrow={`${control.endpoints.length} of 10`}>
        {control.endpoints.length ? (
          <ResponsiveDataSurface
            columns={["URL", "Events", "Status", "Secret", "Last delivery", "Created", "Action"]}
            rowLabels={control.endpoints.map((endpoint) => endpoint.url)}
            rows={control.endpoints.map((endpoint) => [
              <span key="url" className="break-all font-mono text-[12px]">{endpoint.url}</span>,
              <span key="events" className="break-words font-mono text-[11px]">{endpoint.events.join(", ")}</span>,
              endpoint.status === "active" ? <Badge key="status" variant="success">Active</Badge> : <Badge key="status" variant="neutral">{endpoint.status}</Badge>,
              <code key="secret" className="font-mono text-[12px]">…{endpoint.secret_last4}</code>,
              endpoint.last_failure_at && (!endpoint.last_success_at || endpoint.last_failure_at > endpoint.last_success_at)
                ? <span key="delivery" className="text-[var(--text-danger)]">Failing ({endpoint.consecutive_failures} in a row)</span>
                : endpoint.last_success_at ? <LocalDateTime key="delivery" value={endpoint.last_success_at} /> : <span key="delivery">None yet</span>,
              <LocalDateTime key="created" value={endpoint.created_at} />,
              <DeleteEndpoint key="action" endpoint={endpoint} control={control} />,
            ])}
          />
        ) : (
          <EmptyState icon={Webhook}>No endpoints yet. An endpoint receives a signed request when a job finishes, so your system does not have to poll.</EmptyState>
        )}
      </WorkPanel>
      <p className="font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
        Requests are signed in the Standard Webhooks format (<code className="font-mono text-[var(--text-primary)]">webhook-id</code>, <code className="font-mono text-[var(--text-primary)]">webhook-timestamp</code>, <code className="font-mono text-[var(--text-primary)]">webhook-signature</code>) with the endpoint&apos;s secret. Reject requests older than 5 minutes. Failed deliveries are retried 5 times over about 24 hours.
      </p>
    </>
  );
}

/** `/dashboard/ocr/webhooks`: OCR webhook endpoints. */
export function OcrWebhooksView({ refreshKey }: { refreshKey: string }) {
  const result = usePageData(webhooksRead, "ocr-webhooks", refreshKey);
  return (
    <SectionPageSection title="Webhooks" description="Get a signed request when a job finishes instead of polling. Each signing secret is shown once, when the endpoint is added.">
      {result.status === "loading" ? (
        <SectionContentSkeleton heading={false} metrics={0} rows={4} label="Loading your endpoints" />
      ) : result.status === "error" ? (
        <OcrReadFailure error={result.error} retry={result.retry} what="your OCR webhooks" />
      ) : "unavailable" in result.data ? (
        <OcrUnavailable />
      ) : (
        <Endpoints initial={result.data.endpoints} />
      )}
    </SectionPageSection>
  );
}
