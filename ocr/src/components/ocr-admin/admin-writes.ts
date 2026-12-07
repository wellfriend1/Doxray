/**
 * The private Admin OCR writes (`wf-admin` `ocr_operations` and `ai_models`):
 * the model-route editor, clearing a spend review and the AI model switch. Each save carries one request key per intent, so a retry after an
 * uncertain outcome replays the recorded change instead of making another.
 */

import { explainFailure, explainThrown, failureDetail } from "@/lib/errors/explain";
export type OcrAdminOutcome =
  | { ok: true; value: Record<string, unknown> }
  | { ok: false; status: number; code: string | null; message: string; problems: string[]; places: unknown[] }
  | { ok: false; status: 0; code: null; message: string; problems: []; places: [] };

async function post(path: string, body: unknown): Promise<OcrAdminOutcome> {
  let response: Response;
  try {
    response = await fetch(path, {
      method: "POST", credentials: "same-origin", cache: "no-store",
      headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
    });
  } catch {
    return { ok: false, status: 0, code: null, message: failureDetail(explainThrown(null, "save this change", { write: true })), problems: [], places: [] };
  }
  const result: unknown = await response.json().catch(() => null);
  const value = result && typeof result === "object" && !Array.isArray(result) ? result as Record<string, unknown> : {};
  if (response.ok) return { ok: true, value };
  const text = (key: string) => typeof value[key] === "string" ? value[key] as string : null;
  const problems = Array.isArray(value.problems) ? value.problems.filter((p): p is string => typeof p === "string") : [];
  // A refused route table also names each problem's route, step and field (`places`, in the same order).
  const places = Array.isArray(value.places) && value.places.length === problems.length ? value.places : [];
  // Batch 17 (QF-3720): why (the server's own reason), what to do next and the reference.
  return { ok: false, status: response.status, code: text("code"), message: failureDetail(explainFailure({ status: response.status, body: value, headers: response.headers, action: "save this change", write: true })), problems, places };
}

/** Checks a route table without saving it. */
export function checkOcrRoutes(config: unknown | null) {
  return post("/api/admin/ocr/routes", { config, validateOnly: true });
}

/** Saves a route table (`null`: the workers' built-in routes) against the revision the editor read. */
export function saveOcrRoutes(body: { config: unknown | null; reason: string; expectedRevision: string; idempotencyKey: string }) {
  return post("/api/admin/ocr/routes", body);
}

/**
 * QF-6400: one AI model registry or switch command (`add`, `update`, `test`,
 * `enable`, `disable`, `switch`); the server audits each one.
 */
export function saveOcrModels(body: Record<string, unknown> & { action: string; idempotencyKey: string }) {
  return post("/api/admin/ocr/models", body);
}

/** Ends an account's spend review. */
export function clearOcrSpendReview(userId: string, body: { reason: string; idempotencyKey: string }) {
  return post(`/api/admin/ocr/spend-reviews/${encodeURIComponent(userId)}/clear`, body);
}
