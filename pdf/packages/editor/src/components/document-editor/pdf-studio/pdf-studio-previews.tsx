"use client";

import * as React from "react";

import { boxToCss, transformPoint } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { composeMatrix } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { PagePreviewStore, invert, type Box, type PagePreview } from "@/components/document-editor/pdf-studio/pdf-studio-preview-logic";
import type { PdfMatrix, Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";

export { PagePreviewStore, inkWithin, paperAround, previewsOf, type PagePreview, type PreviewContext } from "@/components/document-editor/pdf-studio/pdf-studio-preview-logic";

/** QF-9040: one preview store for the editor's lifetime. */
export function usePagePreviews() {
  const [store] = React.useState(() => new PagePreviewStore());
  React.useEffect(() => () => store.dispose(), [store]);
  return store;
}

const NONE: PagePreview[] = [];

/** A ghost's pixels, drawn from the copy taken when the edit was made. */
function Snapshot({ canvas, style }: { canvas: HTMLCanvasElement; style: React.CSSProperties }) {
  const target = React.useRef<HTMLCanvasElement>(null);
  React.useLayoutEffect(() => {
    target.current?.getContext("2d")?.drawImage(canvas, 0, 0);
  }, [canvas]);
  return <canvas ref={target} width={canvas.width} height={canvas.height} style={{ ...style, display: "block" }} />;
}

/** The previews of one page, over its raster and under its tools. */
export function PdfStudioPreviewLayer({ store, page, transform, cssPerPoint }: { store: PagePreviewStore; page: number; transform: Transform | null; cssPerPoint: number }) {
  const items = React.useSyncExternalStore(store.subscribe, () => store.itemsOf(page), () => NONE);
  if (!items.length || !transform) return null;
  const point = (x: number, y: number) => {
    const [px, py] = transformPoint(transform, x, y);
    return [px * cssPerPoint, py * cssPerPoint] as const;
  };
  const box = (b: Box) => boxToCss(transform, b, cssPerPoint);
  // User space to CSS pixels of the page, as a matrix.
  const S: PdfMatrix = { a: transform[0] * cssPerPoint, b: transform[1] * cssPerPoint, c: transform[2] * cssPerPoint, d: transform[3] * cssPerPoint, e: transform[4] * cssPerPoint, f: transform[5] * cssPerPoint };
  const Sinv = invert(S);
  const svg: React.ReactNode[] = [];
  const html: React.ReactNode[] = [];
  items.forEach((item, index) => {
    const key = `${item.kind}:${index}`;
    switch (item.kind) {
      case "cover": {
        const b = box(item.box);
        html.push(<div key={key} data-preview="cover" className="absolute" style={{ ...b, background: item.color ?? "color-mix(in srgb, white 82%, transparent)" }} />);
        break;
      }
      case "ghost": {
        const b = box(item.source);
        const m = composeMatrix(S, composeMatrix(item.matrix, Sinv));
        html.push(<div key={`${key}:from`} data-preview="ghost-from" className="absolute" style={{ ...b, background: item.cover ?? "color-mix(in srgb, white 70%, transparent)" }} />);
        html.push(
          <div key={key} data-preview="ghost" className="absolute left-0 top-0 size-0" style={{ transform: `matrix(${m.a}, ${m.b}, ${m.c}, ${m.d}, ${m.e}, ${m.f})`, transformOrigin: "0 0" }}>
            {item.snapshot ? <Snapshot canvas={item.snapshot} style={{ position: "absolute", ...b }} /> : <div className="absolute border border-dashed border-[var(--border-brand)]" style={b} />}
          </div>,
        );
        break;
      }
      case "quads":
        for (const [q, quad] of item.quads.entries()) {
          const b = box(quad);
          if (item.style === "highlight") html.push(<div key={`${key}:${q}`} data-preview="highlight" className="absolute mix-blend-multiply" style={{ ...b, background: item.color, opacity: 0.45 }} />);
          else html.push(<div key={`${key}:${q}`} data-preview={item.style} className="absolute" style={{ left: b.left, width: b.width, top: item.style === "underline" ? b.top + b.height - Math.max(1, cssPerPoint) : b.top + b.height / 2, height: Math.max(1, cssPerPoint), background: item.color }} />);
        }
        break;
      case "strokes":
        svg.push(
          <g key={key} data-preview="strokes" opacity={item.opacity} style={item.multiply ? { mixBlendMode: "multiply" } : undefined}>
            {item.strokes.map((stroke, s) => (
              <polyline key={s} points={stroke.map(([x, y]) => point(x, y).join(",")).join(" ")} fill="none" stroke={item.color} strokeWidth={Math.max(1, item.width * cssPerPoint)} strokeLinecap="round" strokeLinejoin="round" />
            ))}
          </g>,
        );
        break;
      case "shape": {
        const b = box(item.box);
        const width = Math.max(item.stroke ? 1 : 0, item.width * cssPerPoint);
        svg.push(
          item.shape === "ellipse" ? (
            <ellipse key={key} data-preview="shape" cx={b.left + b.width / 2} cy={b.top + b.height / 2} rx={Math.max(0, b.width / 2 - width / 2)} ry={Math.max(0, b.height / 2 - width / 2)} fill={item.fill ?? "none"} stroke={item.stroke ?? "none"} strokeWidth={width} />
          ) : (
            <rect key={key} data-preview="shape" x={b.left + width / 2} y={b.top + width / 2} width={Math.max(0, b.width - width)} height={Math.max(0, b.height - width)} fill={item.fill ?? "none"} stroke={item.stroke ?? "none"} strokeWidth={width} />
          ),
        );
        break;
      }
      case "line": {
        const [x1, y1] = point(...item.from);
        const [x2, y2] = point(...item.to);
        svg.push(<line key={key} data-preview="line" x1={x1} y1={y1} x2={x2} y2={y2} stroke={item.color} strokeWidth={Math.max(1, item.width * cssPerPoint)} />);
        break;
      }
      case "image": {
        const b = box(item.box);
        // eslint-disable-next-line @next/next/no-img-element -- the person's own image, shown until the page repaints
        html.push(<img key={key} data-preview="image" alt="" src={item.src} className="absolute object-fill" style={b} />);
        break;
      }
      case "stamp": {
        const b = box(item.box);
        html.push(
          <div key={key} data-preview="stamp" className="absolute flex items-center justify-center overflow-hidden border-2 font-ui font-bold uppercase" style={{ ...b, borderColor: item.color, color: item.color, fontSize: Math.max(8, b.height * 0.42) }}>
            {item.label}
          </div>,
        );
        break;
      }
      case "text": {
        const b = box(item.box);
        html.push(
          <div
            key={key}
            data-preview="text"
            className="absolute overflow-visible whitespace-pre-wrap"
            style={{
              ...b,
              background: item.cover ?? undefined,
              fontFamily: `"${item.family}", sans-serif`,
              fontSize: item.size * cssPerPoint,
              lineHeight: item.lineHeight ?? 1.2,
              fontWeight: item.weight,
              fontStyle: item.italic ? "italic" : undefined,
              color: item.color,
              textAlign: item.align,
            }}
          >
            {item.text}
          </div>,
        );
        break;
      }
    }
  });
  return (
    <div className="pointer-events-none absolute inset-0 overflow-hidden" aria-hidden="true" data-ui="pdf-studio-previews">
      {html}
      {svg.length ? <svg className="absolute inset-0 size-full overflow-visible">{svg}</svg> : null}
    </div>
  );
}
