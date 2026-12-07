"use client";

import * as React from "react";

import { CopyButton } from "@/components/dashboard/webhooks/webhook-ui";
import { WorkPanel } from "@/components/dashboard/primitives";
import { Segmented } from "@/components/ui/segmented";
import { ocrKeySnippet, type OcrSnippetLanguage } from "@/lib/ocr/snippets";

const LANGUAGES: Array<{ value: OcrSnippetLanguage; label: string }> = [
  { value: "curl", label: "curl" },
  { value: "python", label: "Python" },
  { value: "node", label: "Node.js" },
];

/** The Keys screen's quick start: the same three calls in curl, Python and Node.js, each with a copy button. */
export function OcrKeySnippets() {
  const [language, setLanguage] = React.useState<OcrSnippetLanguage>("curl");
  // Mounted in the browser only (after the keys load): the examples use the page's own origin.
  const [origin] = React.useState(() => (typeof window === "undefined" ? "https://wellfriend.dev" : window.location.origin));
  const code = ocrKeySnippet(language, origin);
  const label = LANGUAGES.find((item) => item.value === language)?.label ?? language;
  return (
    <WorkPanel title="Quick start" eyebrow="Upload a file, follow the job, fetch the result">
      <div className="grid min-w-0 gap-3">
        <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
          <Segmented<OcrSnippetLanguage> ariaLabel="Language" options={LANGUAGES} value={language} onChange={setLanguage} getPanelId={() => "ocr-key-snippet"} />
          <CopyButton value={code} label={`the ${label} example`} />
        </div>
        <pre id="ocr-key-snippet" role="tabpanel" tabIndex={0} aria-label={`${label} example`} className="max-h-96 min-w-0 overflow-auto rounded-[var(--wf-control-radius)] border border-[var(--border-default)] bg-[var(--bg-elevated)] p-3 font-mono text-[12px] leading-5 text-[var(--text-primary)]">
          <code>{code}</code>
        </pre>
        <p className="font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
          Set <code className="font-mono text-[var(--text-primary)]">WELLFRIEND_OCR_KEY</code> to a key from this page on your server. A test key returns a fixed sample and uses no pages.
        </p>
      </div>
    </WorkPanel>
  );
}
