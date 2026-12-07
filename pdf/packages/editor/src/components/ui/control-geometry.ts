import { cn } from "@/lib/utils";

/**
 * The one geometry for every Wellfriend text-entry and select-like control:
 * `Input`, `Textarea`, `SearchField`, `PremiumSelect`,
 * `WellfriendDateTimePicker` and the dashboard wrappers built on them.
 *
 * - Height comes from the density: `default` is 44px for forms and list
 *   toolbars; `compact` is 36px, the height of `Button` sm and icon, for a
 *   control that sits inside a toolbar or a record row; `toolbar` is 28px,
 *   for a control inside a dense editor command bar or status bar (PDF
 *   Studio's page box and zoom field), where 36px would cost the canvas
 *   its height.
 * - The frame is one 1px `--border-default` border, 8px radius (the same
 *   radius as `Button`) and no shadow.
 *
 * Pages choose a density; they never pass their own height, border, radius
 * or shadow (`scripts/frontend-shared-primitives-contract-tests.mjs`).
 */
// QF-2818: compact is 40px below a desktop window (as Button sm is), 36px on desktop.
export const CONTROL_HEIGHT = { default: "h-11", compact: "h-10 xl:h-9", toolbar: "h-10 xl:h-7" } as const;

export type ControlDensity = keyof typeof CONTROL_HEIGHT;

export const CONTROL_FRAME = "rounded-[var(--wf-control-radius)] border border-[var(--border-default)] shadow-none";

/** Height plus frame for one control at the given density. */
export function controlGeometry(density: ControlDensity = "default") {
  return cn(CONTROL_HEIGHT[density], CONTROL_FRAME);
}
