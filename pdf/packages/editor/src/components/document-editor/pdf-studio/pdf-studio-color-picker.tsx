"use client";

import * as React from "react";

import { Input } from "@/components/ui/input";
import { Segmented } from "@/components/ui/segmented";
import { DashboardNumberInput } from "@/components/dashboard/controls";
import { hexToRgb, paintToCss, rgbToHex } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import type { Rgb } from "@/components/document-editor/pdf-studio/pdf-studio-types";

type Mode = "rgb" | "cmyk" | "spot";

function modeOf(paint: Rgb): Mode {
  if ("spot" in paint) return "spot";
  if ("c" in paint) return "cmyk";
  return "rgb";
}

const percent = (value: number) => Math.round(value * 100);
const fraction = (value: number) => Math.max(0, Math.min(100, value)) / 100;

/** RGB to an approximate CMYK (for switching modes). */
function toCmyk(paint: Rgb) {
  if ("c" in paint) return { c: paint.c, m: paint.m, y: paint.y, k: paint.k };
  const k = 1 - Math.max(paint.r, paint.g, paint.b);
  const scale = k >= 1 ? 0 : 1 / (1 - k);
  const round = (v: number) => Math.round(v * 1000) / 1000;
  return { c: round((1 - paint.r - k) * scale), m: round((1 - paint.g - k) * scale), y: round((1 - paint.b - k) * scale), k: round(k) };
}

/**
 * A paint picker for the editor: device RGB, device CMYK (written to the PDF
 * as `k`/`K`), or a named spot colour (a `/Separation` colour space with its
 * CMYK alternate and a tint). The swatch previews the alternate on screen.
 */
export function PdfStudioColorPicker({ label, value, onChange, density = "default" }: { label: string; value: Rgb; onChange: (paint: Rgb) => void; density?: "default" | "toolbar" }) {
  const dense = density === "toolbar";
  const mode = modeOf(value);
  const cmyk = toCmyk(value);
  const [spotName, setSpotName] = React.useState("spot" in value ? value.spot : "PANTONE 286 C");

  function setMode(next: Mode) {
    if (next === mode) return;
    if (next === "rgb") onChange(hexToRgb(paintToCss(value)));
    else if (next === "cmyk") onChange(cmyk);
    else onChange({ spot: spotName, tint: 1, ...cmyk });
  }

  function setChannel(channel: "c" | "m" | "y" | "k", amount: number) {
    const next = { ...cmyk, [channel]: fraction(amount) };
    onChange("spot" in value ? { ...value, ...next } : next);
  }

  return (
    <fieldset className="space-y-2" aria-label={label}>
      <div className="flex items-center justify-between gap-2">
        <legend className="font-ui text-xs text-[var(--text-secondary)]">{label}</legend>
        <span aria-hidden="true" className="size-5 rounded border border-[var(--border-default)]" style={{ background: paintToCss(value) }} />
      </div>
      <Segmented
        density={density}
        ariaLabel={`${label} colour model`}
        semantics="radio"
        value={mode}
        onChange={setMode}
        options={[
          { value: "rgb", label: "RGB" },
          { value: "cmyk", label: "CMYK" },
          { value: "spot", label: "Spot" },
        ]}
      />
      {mode === "rgb" ? (
        <Input type="color" density={dense ? "toolbar" : "default"} className={dense ? "cursor-pointer p-0.5" : undefined} aria-label={`${label} (RGB)`} value={rgbToHex("r" in value ? value : hexToRgb(paintToCss(value)))} onChange={(event) => onChange(hexToRgb(event.target.value))} />
      ) : null}
      {mode === "spot" ? (
        <div className="grid grid-cols-[1fr_88px] items-end gap-2">
          <label className="space-y-1 font-ui text-xs text-[var(--text-secondary)]">
            Spot name
            <Input
              density={dense ? "toolbar" : "compact"}
              value={spotName}
              maxLength={63}
              onChange={(event) => {
                setSpotName(event.target.value);
                if ("spot" in value && event.target.value.trim()) onChange({ ...value, spot: event.target.value.trim() });
              }}
            />
          </label>
          <div className="space-y-1">
            <span className="font-ui text-xs text-[var(--text-secondary)]" aria-hidden="true">Tint %</span>
            <DashboardNumberInput label={`${label} tint percent`} value={"spot" in value ? percent(value.tint) : 100} min={0} max={100} onChange={(amount) => "spot" in value && onChange({ ...value, tint: fraction(amount) })} />
          </div>
        </div>
      ) : null}
      {mode !== "rgb" ? (
        <div className="grid grid-cols-4 gap-1.5">
          {(["c", "m", "y", "k"] as const).map((channel) => (
            <div key={channel} className="space-y-1">
              <span className="font-ui text-[11px] uppercase text-[var(--text-tertiary)]" aria-hidden="true">{channel} %</span>
              <DashboardNumberInput label={`${label} ${channel.toUpperCase()} percent`} value={percent(cmyk[channel])} min={0} max={100} onChange={(amount) => setChannel(channel, amount)} />
            </div>
          ))}
        </div>
      ) : null}
      {mode === "spot" ? <p className="text-help text-[var(--text-tertiary)]">Printed as the named ink; viewers without it show the CMYK alternate.</p> : null}
    </fieldset>
  );
}
