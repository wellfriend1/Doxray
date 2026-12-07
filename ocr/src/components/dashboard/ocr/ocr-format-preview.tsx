"use client";

import * as React from "react";
import { ChevronLeft, ChevronRight, Copy } from "lucide-react";

import { writeClipboard } from "@/components/dashboard/api-snippet-recipe";
import { WorkPanel } from "@/components/dashboard/primitives";
import { useElementWidth, usePdfDocument } from "@/components/tool-workspace/media";
import { usePageText } from "@/components/tool-workspace/ocr-workspace";
import { FileCard, FilePreview, PdfPage } from "@/components/tool-workspace/previews";
import { Alert } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { PremiumSelect } from "@/components/ui/premium-select";
import { fetchOcrResultFile, type OcrJob } from "@/lib/ocr/api";
import { ocrErrorMessage } from "@/lib/ocr/errors";
import { OCR_PREVIEW_KINDS, ocrFormat, ocrFormatLabel, ocrOfficeNote, ocrPreviewFormats } from "@/lib/ocr/formats";

/**
 * QF-9603: a finished job's result in the format chosen for it, previewed as the file it downloads as. The job page
 * used to show only the page beside its text, whatever was chosen, so a Searchable PDF or a Word file looked like
 * plain text. A searchable PDF shows its own pages with every line of its text layer marked (what can be selected
 * and copied) and that text beside it; every other format is the downloaded file itself.
 */

function SearchablePdfPreview({ blob, name }: { blob: Blob; name: string }) {
  const { doc, pages, error } = usePdfDocument(blob);
  const [page, setPage] = React.useState(1);
  const { lines, size } = usePageText(doc, page);
  const [zoneRef, zoneWidth] = useElementWidth<HTMLDivElement>();
  const [copied, setCopied] = React.useState(false);
  const width = Math.max(160, Math.min(560, zoneWidth - 16));
  const scale = size ? width / size.width : 0;
  const text = lines.map((line) => line.text).join("\n");
  if (error) return <Alert tone="danger">{error}</Alert>;
  return (
    <div className="grid min-w-0 gap-3 xl:grid-cols-[minmax(0,1fr)_320px]" data-ui="ocr-format-preview-pdf">
      <div ref={zoneRef} className="flex min-w-0 flex-col items-center gap-2">
        {doc && zoneWidth > 0 ? (
          <span className="relative block" style={{ width }}>
            <PdfPage doc={doc} page={page} width={width} label={`${name}: page ${page} of ${pages}`} />
            {scale
              ? lines.map((line, index) => (
                  <span key={index} aria-hidden="true" className="pointer-events-none absolute rounded-[2px] border border-[color-mix(in_srgb,var(--brand)_55%,transparent)] bg-[color-mix(in_srgb,var(--brand)_10%,transparent)]" style={{ left: line.left * scale, top: line.top * scale, width: line.width * scale, height: line.height * scale }} data-ui="ocr-format-preview-box" />
                ))
              : null}
          </span>
        ) : (
          <span aria-busy="true" className="block h-80 w-64 animate-pulse rounded bg-[var(--bg-hover)]" />
        )}
        {pages > 1 ? (
          <div className="flex items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-elevated)] p-0.5">
            <Button type="button" variant="ghost" size="toolbarIcon" aria-label="Previous page" disabled={page <= 1} onClick={() => setPage(page - 1)}><ChevronLeft size={14} aria-hidden="true" /></Button>
            <span className="min-w-24 text-center font-mono text-[12px] font-bold text-[var(--text-secondary)]" aria-live="polite">{page} of {pages} pages</span>
            <Button type="button" variant="ghost" size="toolbarIcon" aria-label="Next page" disabled={page >= pages} onClick={() => setPage(page + 1)}><ChevronRight size={14} aria-hidden="true" /></Button>
          </div>
        ) : null}
      </div>
      <section aria-label={`Selectable text on page ${page}`} className="flex min-h-0 min-w-0 flex-col rounded-[var(--wf-control-radius)] border border-[var(--border-default)] bg-[var(--bg-elevated)]">
        <div className="flex min-h-11 items-center justify-between gap-2 border-b border-[var(--border-default)] px-3">
          <span className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">Selectable text · page {page} · {lines.length} {lines.length === 1 ? "line" : "lines"}</span>
          <Button type="button" variant="ghost" size="toolbar" disabled={!text} onClick={() => void writeClipboard(text).then(() => setCopied(true), () => setCopied(false))}><Copy size={13} aria-hidden="true" /> {copied ? "Copied" : "Copy text"}</Button>
        </div>
        <div className="max-h-[32rem] min-h-0 flex-1 overflow-y-auto whitespace-pre-wrap break-words p-3 font-ui text-[13px] leading-6 text-[var(--text-primary)]" tabIndex={0} data-ui="ocr-format-preview-layer-text">
          {doc ? (text || "This page of the PDF has no selectable text.") : "Reading the PDF…"}
        </div>
      </section>
    </div>
  );
}

function FormatBody({ format, blob, name }: { format: string; blob: Blob; name: string }) {
  const kind = OCR_PREVIEW_KINDS[format] ?? "text";
  if (kind === "pdf") return <SearchablePdfPreview blob={blob} name={name} />;
  if (kind === "office") return <FileCard name={name} mime={blob.type} bytes={blob.size} note={ocrOfficeNote(name)} />;
  // ALTO is XML: shown as its text, never guessed at.
  const shown = kind === "xml" ? new Blob([blob], { type: "text/plain" }) : blob;
  return <FilePreview blob={shown} name={name} label={`${ocrFormatLabel(format)} result`} />;
}

export function OcrFormatPreview({ job }: { job: OcrJob }) {
  const formats = ocrPreviewFormats(job.result.formats);
  const [format, setFormat] = React.useState(formats[0] ?? "txt");
  const [file, setFile] = React.useState<{ format: string; blob: Blob | null; error: string | null } | null>(null);
  React.useEffect(() => {
    let live = true;
    fetchOcrResultFile(job.id, format).then(
      (blob) => live && setFile({ format, blob, error: null }),
      (error: unknown) => live && setFile({ format, blob: null, error: ocrErrorMessage(error) }),
    );
    return () => {
      live = false;
    };
  }, [job.id, format]);
  const shown = file?.format === format ? file : null;
  const stem = job.input.name.replace(/\.[^.]+$/, "") || "result";
  // A CSV of several tables downloads as a ZIP of CSV files.
  const extension = format === "csv" && shown?.blob?.type === "application/zip" ? "csv.zip" : ocrFormat(format)?.extension ?? format;
  const name = `${stem}-ocr.${extension}`;
  const requested = job.result.formats;
  return (
    <WorkPanel title="Result preview" eyebrow={`${ocrFormatLabel(format)}, as it downloads`}>
      <div className="grid min-w-0 gap-3" data-ui="ocr-format-preview" data-format={format}>
        {formats.length > 1 ? (
          <div className="max-w-sm">
            <PremiumSelect
              label="Preview"
              value={format}
              onChange={setFormat}
              options={formats.map((value) => ({ value, label: ocrFormatLabel(value), description: value === requested[0] ? "The format chosen for this job" : requested.includes(value) ? "Chosen for this job too" : "Always available" }))}
            />
          </div>
        ) : null}
        {shown?.error ? (
          <Alert tone="danger">{shown.error}</Alert>
        ) : shown?.blob ? (
          <FormatBody key={format} format={format} blob={shown.blob} name={name} />
        ) : (
          <span aria-busy="true" className="block h-48 w-full animate-pulse rounded bg-[var(--bg-hover)]" />
        )}
      </div>
    </WorkPanel>
  );
}
