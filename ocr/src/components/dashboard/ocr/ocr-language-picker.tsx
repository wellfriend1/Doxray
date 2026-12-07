"use client";

import { X } from "lucide-react";

import { Button } from "@/components/ui/button";
import { PremiumSelect } from "@/components/ui/premium-select";
import { OCR_LANGUAGES, ocrLanguageName } from "@/lib/ocr/languages";

/**
 * QF-3061 (E14): the OCR language hints as a picker over the published
 * Tier 1 list (shared/contracts/ocr/languages.json), never typed codes. The
 * chosen languages are chips with Remove; a searchable `PremiumSelect` adds
 * one. `value` is the comma-separated list the upload sends.
 */
export function OcrLanguagePicker({ id, value, onChange, max, disabled }: { id: string; value: string; onChange: (value: string) => void; max: number; disabled?: boolean }) {
  const chosen = value.split(",").map((code) => code.trim()).filter(Boolean);
  const full = chosen.length >= max;
  const options = OCR_LANGUAGES.filter((language) => !chosen.includes(language.code)).map((language) => ({ value: language.code, label: language.name, description: language.code }));
  return (
    <div className="grid min-w-0 gap-2" data-ui="ocr-language-picker">
      <PremiumSelect
        id={id}
        label="Languages (optional)"
        value=""
        placeholder={full ? `Up to ${max} languages` : chosen.length ? "Add another language" : "Detect automatically, or add a language"}
        options={options}
        searchable
        disabled={disabled || full}
        onChange={(code) => {
          if (code && !chosen.includes(code)) onChange([...chosen, code].join(","));
        }}
      />
      {chosen.length ? (
        <ul className="flex min-w-0 flex-wrap gap-1.5" aria-label="Chosen languages">
          {chosen.map((code) => (
            <li key={code} className="inline-flex min-h-9 items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-page)] py-0.5 pl-3 pr-0.5 font-ui text-[13px] font-semibold text-[var(--text-primary)]">
              {ocrLanguageName(code)}
              <Button type="button" variant="ghost" size="toolbarIcon" disabled={disabled} aria-label={`Remove ${ocrLanguageName(code)}`} onClick={() => onChange(chosen.filter((item) => item !== code).join(","))}>
                <X size={14} aria-hidden="true" />
              </Button>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
