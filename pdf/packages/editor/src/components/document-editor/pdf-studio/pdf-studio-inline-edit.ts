import { createContext, useCallback, useRef, useState, type FocusEvent, type MouseEvent } from "react";
import type { OperationFeedbackState } from "@/components/ui/operation-feedback";
import type { EditorOperation } from "./pdf-studio-types";

export const INLINE_EDIT = "[data-pdf-inline-edit]";

// Blur starts an asynchronous edit. File actions must wait for its outcome.
export const InlineEditContext = createContext<(commit: () => Promise<boolean>) => void>((commit) => {
  void commit();
});

function isInlineEdit(target: EventTarget | null): target is HTMLElement {
  return target instanceof HTMLElement && target.matches(INLINE_EDIT);
}

// The click must reach the file command before blur can disable its button.
export function preserveInlineEditFocus(event: MouseEvent<HTMLButtonElement>) {
  if (event.button !== 0) return;
  const focused = document.activeElement;
  const studio = event.currentTarget.closest('[data-ui="pdf-studio"]');
  if (isInlineEdit(focused) && studio?.contains(focused)) event.preventDefault();
}

export function usePdfStudioEditState(setFeedback: (feedback: OperationFeedbackState) => void) {
  const [operations, setOperations] = useState<EditorOperation[]>([]);
  const [step, setStep] = useState(0);
  // File actions can resume before React renders the state updates from the edit.
  const history = useRef({ operations, step });
  const updateHistory = useCallback((operations: EditorOperation[], step: number) => {
    history.current = { operations, step };
    setOperations(operations);
    setStep(step);
  }, []);
  const root = useRef<HTMLDivElement>(null);
  const [focused, setFocused] = useState(false);
  const commits = useRef(new Set<Promise<boolean>>());
  const track = useCallback((commit: () => Promise<boolean>) => {
    const pending = commit().catch((error: unknown) => {
      setFeedback({ tone: "error", title: "The edit was not applied", message: error instanceof Error ? error.message : String(error) });
      return false;
    });
    commits.current.add(pending);
    void pending.then(() => commits.current.delete(pending));
  }, [setFeedback]);

  async function finish() {
    const field = document.activeElement;
    if (isInlineEdit(field) && root.current?.contains(field)) {
      if (field.dataset.pdfInlineEdit === "composing") return false;
      field.blur();
    }
    return (await Promise.all(commits.current)).every(Boolean);
  }

  const inlineEdit = {
    root, focused, track, finish,
    onFocusCapture: (event: FocusEvent<HTMLDivElement>) => setFocused(isInlineEdit(event.target)),
    onBlurCapture: (event: FocusEvent<HTMLDivElement>) => {
      if (isInlineEdit(event.target)) setFocused(isInlineEdit(event.relatedTarget));
    },
  };
  return { operations, step, history, updateHistory, inlineEdit };
}
