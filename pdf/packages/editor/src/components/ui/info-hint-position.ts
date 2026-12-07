export type InfoHintViewport = { left: number; top: number; width: number; height: number };

// CSS-pixel geometry, including the visual viewport's offset when a mobile
// keyboard/zoom reduces the usable screen. The caller supplies measured content.
export function infoHintPosition(input: { trigger: { top: number; bottom: number; right: number };
  viewport: InfoHintViewport; contentHeight?: number }) {
  const { trigger, viewport } = input;
  if (![trigger.top, trigger.bottom, trigger.right, viewport.left, viewport.top, viewport.width, viewport.height].every(Number.isFinite) ||
    viewport.width <= 0 || viewport.height <= 0 || (input.contentHeight !== undefined && (!Number.isFinite(input.contentHeight) || input.contentHeight <= 0)))
    throw new Error("Help positioning requires finite viewport geometry.");
  const padding = Math.min(12, viewport.width / 4, viewport.height / 4);
  const gap = 8;
  const width = Math.min(304, viewport.width - padding * 2);
  const maxHeight = Math.min(320, viewport.height - padding * 2);
  const height = Math.min(input.contentHeight ?? 180, maxHeight);
  const minimumTop = viewport.top + padding;
  const maximumTop = viewport.top + viewport.height - padding - height;
  const below = trigger.bottom + gap;
  const above = trigger.top - height - gap;
  const preferredTop = below + height <= viewport.top + viewport.height - padding ? below : above;
  const top = Math.max(minimumTop, Math.min(preferredTop, maximumTop));
  const left = Math.max(viewport.left + padding, Math.min(trigger.right - width, viewport.left + viewport.width - width - padding));
  return { left, top, width, maxHeight };
}
