import * as React from "react";

/** Overlays that own every key while focused (a menu, a dialog, a list of options). */
const MODAL = '[role="menu"], [role="dialog"], [role="alertdialog"], [role="listbox"], [role="combobox"]';
/** Controls that own their plain keys (arrows, Home, End, Enter) but not Ctrl shortcuts. */
const NAVIGABLE = '[role="tablist"], [role="slider"], [role="radiogroup"], [role="toolbar"] [aria-pressed]';

/**
 * PDF Studio's keyboard shortcuts (docs/pdf-editor/README.md, Keyboard): one
 * window listener for the editor's lifetime that always calls the latest
 * handler. `inField` is true while a text field has focus (the paragraph
 * editor, a properties field, the find box) or a control that uses the plain
 * keys itself (a tab row, a slider): there only Ctrl/Cmd shortcuts act, and
 * the handler leaves Ctrl+Z to the field. Keys inside a menu or dialog are
 * left to it.
 */
export function usePdfStudioShortcuts(handler: (event: KeyboardEvent, context: { inField: boolean; inText: boolean }) => void) {
  const onKey = React.useEffectEvent((event: KeyboardEvent) => {
    if (event.defaultPrevented || event.isComposing || event.key === "Process") return;
    const target = event.target as HTMLElement | null;
    // QF-9043: a modal that holds the editor itself (the guest editor's full-window dialog) is not a menu or dialog
    // over the editor: its keys are the editor's (Undo, Delete, Ctrl+A were dead in the guest editor).
    const modal = target?.closest?.(MODAL);
    if (modal && !modal.querySelector('[data-ui="pdf-studio"]')) return;
    const inText = Boolean(target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT" || target.isContentEditable));
    const inNavigable = Boolean(target?.closest?.(NAVIGABLE));
    if (inNavigable && !inText && !(event.ctrlKey || event.metaKey)) return;
    handler(event, { inField: inText || inNavigable, inText });
  });
  React.useEffect(() => {
    const listener = (event: KeyboardEvent) => onKey(event);
    window.addEventListener("keydown", listener);
    return () => window.removeEventListener("keydown", listener);
  }, []);
}
