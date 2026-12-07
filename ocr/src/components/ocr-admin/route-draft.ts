/**
 * The model-route form's draft (`/admin/operations/ocr/routes`, architecture
 * §7.1): the route table the engine reads (`ocr_core::routing::RouteConfig`)
 * as editable fields, and back. The form and the Advanced JSON view edit the
 * same draft; Check and Save send `ocrRouteConfigOf(draft).config`, and the
 * server's one structural validator answers each problem with the route,
 * step and field it names (`RouteTable::check`), which `ocrRouteProblemsByPlace`
 * puts next to that field. Nothing here imports, so the contract tests load it.
 */

/** `ocr_core::routing::Role`, in its declared order. */
export const OCR_ROUTE_ROLES = ["transcribe", "transcribe_region", "reread", "consensus_read", "layout_hint", "table_structure", "classify", "extract", "repair", "build_schema", "verify"] as const;
export const OCR_ROUTE_TIERS = ["fast", "standard", "high"] as const;
export const OCR_ROUTE_MODES = ["cascade", "ensemble"] as const;
export const OCR_STEP_EFFORTS = ["low", "medium", "high", "xhigh", "max"] as const;
export const OCR_STEP_THINKING = ["off", "adaptive"] as const;
/** `RouteStep`'s fields, in its serialized order (the optional ones: `tile_min_text_height_px`, `shadow`). */
export const OCR_STEP_FIELDS = ["model", "effort", "thinking", "max_output_tokens", "image_long_edge", "tile_min_text_height_px", "prompt_version", "shadow"] as const;
/** `Route`'s fields, in its serialized order. */
export const OCR_ROUTE_FIELDS = ["role", "tier", "tenant", "mode", "steps"] as const;
/** The pipeline's tiling threshold when a step names none (ocr_core::routing::RouteStep). */
export const OCR_DEFAULT_TILE_MIN_TEXT_HEIGHT_PX = 12;

export type OcrRouteRole = (typeof OCR_ROUTE_ROLES)[number];
export type OcrRouteTier = (typeof OCR_ROUTE_TIERS)[number];
export type OcrRouteMode = (typeof OCR_ROUTE_MODES)[number];
export type OcrStepEffort = (typeof OCR_STEP_EFFORTS)[number];
export type OcrStepThinking = (typeof OCR_STEP_THINKING)[number];
export type OcrStepField = (typeof OCR_STEP_FIELDS)[number];

/** One step as the form edits it: numbers as typed, `runs` for whether it is a shadow. */
export type OcrStepDraft = {
  id: string;
  model: string;
  effort: OcrStepEffort;
  thinking: OcrStepThinking;
  max_output_tokens: string;
  image_long_edge: string;
  /** Empty: the pipeline's default. */
  tile_min_text_height_px: string;
  prompt_version: string;
  /** `chain`: a cascade level or ensemble member; `shadow`: sampled and scored, never returned. */
  runs: "chain" | "shadow";
  sample_rate: string;
};

export type OcrRouteDraft = {
  id: string;
  role: OcrRouteRole;
  tier: OcrRouteTier;
  /** Empty: every account. */
  tenant: string;
  mode: OcrRouteMode;
  steps: OcrStepDraft[];
};

export type OcrRoutesDraft = { version: number; routes: OcrRouteDraft[] };

/** Where a problem is, as the server names it (`RouteProblem`) or the form finds it. */
export type OcrRoutePlace = { role: string | null; tier: string | null; tenant: string | null; step: number | null; field: string | null };
export type OcrRouteProblem = { text: string; place: OcrRoutePlace | null };

let nextId = 0;
const newId = (prefix: string) => `${prefix}${(nextId += 1)}`;

const isObject = (value: unknown): value is Record<string, unknown> => Boolean(value) && typeof value === "object" && !Array.isArray(value);
const oneOf = <T extends string>(list: readonly T[], value: unknown): value is T => typeof value === "string" && (list as readonly string[]).includes(value);
const unknownKeys = (value: Record<string, unknown>, known: readonly string[]) => Object.keys(value).filter((key) => !known.includes(key));
const numberText = (value: unknown) => (typeof value === "number" && Number.isFinite(value) ? String(value) : "");

/**
 * The draft of a route table, or why the form cannot show it (the Advanced
 * JSON view still can). Only what the engine's types allow is accepted, so
 * the form never drops a field it does not show.
 */
export function ocrRoutesDraftOf(config: unknown): { ok: true; draft: OcrRoutesDraft } | { ok: false; problem: string } {
  const refuse = (problem: string) => ({ ok: false as const, problem: `${problem} Fix it in the Advanced (JSON) view.` });
  if (!isObject(config) || !Array.isArray(config.routes)) return refuse("The table is not { \"version\": 1, \"routes\": [...] }.");
  const extra = unknownKeys(config, ["version", "routes"]);
  if (extra.length) return refuse(`The table has fields the form does not edit: ${extra.join(", ")}.`);
  if (typeof config.version !== "number") return refuse("The table's version is not a number.");
  const routes: OcrRouteDraft[] = [];
  for (const [index, route] of config.routes.entries()) {
    const at = `Route ${index + 1}`;
    if (!isObject(route)) return refuse(`${at} is not an object.`);
    const extraRoute = unknownKeys(route, OCR_ROUTE_FIELDS);
    if (extraRoute.length) return refuse(`${at} has fields the form does not edit: ${extraRoute.join(", ")}.`);
    if (!oneOf(OCR_ROUTE_ROLES, route.role)) return refuse(`${at} has an unknown role.`);
    if (!oneOf(OCR_ROUTE_TIERS, route.tier)) return refuse(`${at} has an unknown tier.`);
    if (route.tenant !== undefined && route.tenant !== null && typeof route.tenant !== "string") return refuse(`${at}'s tenant is not text.`);
    if (route.mode !== undefined && !oneOf(OCR_ROUTE_MODES, route.mode)) return refuse(`${at} has an unknown mode.`);
    if (!Array.isArray(route.steps)) return refuse(`${at} has no list of steps.`);
    const steps: OcrStepDraft[] = [];
    for (const [stepIndex, step] of route.steps.entries()) {
      const stepAt = `${at} step ${stepIndex + 1}`;
      if (!isObject(step)) return refuse(`${stepAt} is not an object.`);
      const extraStep = unknownKeys(step, OCR_STEP_FIELDS);
      if (extraStep.length) return refuse(`${stepAt} has fields the form does not edit: ${extraStep.join(", ")}.`);
      if (typeof step.model !== "string" || typeof step.prompt_version !== "string") return refuse(`${stepAt} needs a model and a prompt version as text.`);
      if (!oneOf(OCR_STEP_EFFORTS, step.effort) || !oneOf(OCR_STEP_THINKING, step.thinking)) return refuse(`${stepAt} has an unknown effort or thinking setting.`);
      const shadow = step.shadow;
      if (shadow !== undefined && shadow !== null && !(isObject(shadow) && unknownKeys(shadow, ["sample_rate"]).length === 0)) return refuse(`${stepAt}'s shadow is not { "sample_rate": ... }.`);
      steps.push({
        id: newId("step"),
        model: step.model,
        effort: step.effort,
        thinking: step.thinking,
        max_output_tokens: numberText(step.max_output_tokens),
        image_long_edge: numberText(step.image_long_edge),
        tile_min_text_height_px: numberText(step.tile_min_text_height_px),
        prompt_version: step.prompt_version,
        runs: isObject(shadow) ? "shadow" : "chain",
        sample_rate: isObject(shadow) ? numberText(shadow.sample_rate) : "",
      });
    }
    routes.push({ id: newId("route"), role: route.role, tier: route.tier, tenant: typeof route.tenant === "string" ? route.tenant : "", mode: route.mode ?? "cascade", steps });
  }
  return { ok: true, draft: { version: config.version, routes } };
}

/** A number the form reads, or why not. */
function readNumber(text: string, whole: boolean): number | null {
  const trimmed = text.trim();
  if (!trimmed || !(whole ? /^\d+$/ : /^\d+(\.\d+)?$|^\.\d+$/).test(trimmed)) return null;
  const value = Number(trimmed);
  return Number.isFinite(value) ? value : null;
}

/**
 * The route table of a draft, in the engine's field order, with every typed
 * number that cannot be read as a problem at its field. The table is sent
 * only when there are none; the ranges are the server's to check.
 */
export function ocrRouteConfigOf(draft: OcrRoutesDraft): { config: { version: number; routes: Array<Record<string, unknown>> }; problems: OcrRouteProblem[] } {
  const problems: OcrRouteProblem[] = [];
  const routes = draft.routes.map((route) => {
    const tenant = route.tenant.trim();
    const place = (step: number, field: string): OcrRoutePlace => ({ role: route.role, tier: route.tier, tenant: tenant || null, step, field });
    const steps = route.steps.map((step, index) => {
      const number = (field: OcrStepField, text: string, whole: boolean, message: string) => {
        const value = readNumber(text, whole);
        if (value === null) problems.push({ text: message, place: place(index, field) });
        return value ?? text;
      };
      const out: Record<string, unknown> = {
        model: step.model,
        effort: step.effort,
        thinking: step.thinking,
        max_output_tokens: number("max_output_tokens", step.max_output_tokens, true, "Enter a whole number of tokens."),
        image_long_edge: number("image_long_edge", step.image_long_edge, true, "Enter a whole number of pixels."),
      };
      if (step.tile_min_text_height_px.trim()) out.tile_min_text_height_px = number("tile_min_text_height_px", step.tile_min_text_height_px, false, "Enter a number of pixels, or leave it empty for the default.");
      out.prompt_version = step.prompt_version;
      if (step.runs === "shadow") out.shadow = { sample_rate: number("shadow", step.sample_rate, false, "Enter the share of requests as a number above 0 and up to 1.") };
      return out;
    });
    const out: Record<string, unknown> = { role: route.role, tier: route.tier };
    if (tenant) out.tenant = tenant;
    out.mode = route.mode;
    out.steps = steps;
    return out;
  });
  return { config: { version: draft.version, routes }, problems };
}

/** The problems a check or save answered, each with its place (`places[i]` is `problems[i]`'s). */
export function ocrRouteProblemsOf(problems: unknown, places: unknown): OcrRouteProblem[] {
  if (!Array.isArray(problems)) return [];
  const placeList = Array.isArray(places) ? places : [];
  return problems.flatMap((text, index) => {
    if (typeof text !== "string") return [];
    const raw = placeList[index];
    const value = (key: string) => (isObject(raw) && typeof raw[key] === "string" ? (raw[key] as string) : null);
    const place = isObject(raw) ? { role: value("role"), tier: value("tier"), tenant: value("tenant"), step: typeof raw.step === "number" ? raw.step : null, field: value("field") } : null;
    return [{ text, place }];
  });
}

/** The key of one field of one draft route (`step` null: a route field). */
export const ocrRouteFieldKey = (routeId: string, step: number | null, field: string) => `${routeId}:${step ?? "route"}:${field}`;

export type OcrPlacedProblems = {
  /** By `ocrRouteFieldKey`. */
  fields: Record<string, string[]>;
  /** A role's own problems (its standard-tier route is missing). */
  roles: Partial<Record<OcrRouteRole, string[]>>;
  /** Problems that name no place the form shows. */
  general: string[];
};

/**
 * Puts each problem next to the field it names: a place's route is every
 * draft route with its role, tier and tenant (a duplicate names both).
 */
export function ocrRouteProblemsByPlace(draft: OcrRoutesDraft, problems: OcrRouteProblem[]): OcrPlacedProblems {
  const placed: OcrPlacedProblems = { fields: {}, roles: {}, general: [] };
  const add = (map: Record<string, string[]>, key: string, text: string) => { (map[key] ??= []).push(text); };
  for (const problem of problems) {
    const place = problem.place;
    if (!place?.role || !oneOf(OCR_ROUTE_ROLES, place.role)) { placed.general.push(problem.text); continue; }
    if (!place.tier) { (placed.roles[place.role] ??= []).push(problem.text); continue; }
    const routes = draft.routes.filter((route) => route.role === place.role && route.tier === place.tier && (route.tenant.trim() || null) === place.tenant);
    const field = place.field ?? "tier";
    const shown = routes.filter((route) => place.step === null || place.step < route.steps.length);
    if (!shown.length) { placed.general.push(problem.text); continue; }
    for (const route of shown) add(placed.fields, ocrRouteFieldKey(route.id, place.step, field), problem.text);
  }
  return placed;
}

/** A new step: a copy of `from` (the route's last step) running in the chain. */
export function ocrNewStep(from: OcrStepDraft | undefined, role: OcrRouteRole): OcrStepDraft {
  return from
    ? { ...from, id: newId("step"), runs: "chain", sample_rate: "" }
    : { id: newId("step"), model: "", effort: "low", thinking: "off", max_output_tokens: "4000", image_long_edge: "1568", tile_min_text_height_px: "", prompt_version: `${role}-v1`, runs: "chain", sample_rate: "" };
}

/**
 * A new route for `role`: the first tier it has no every-account route for
 * (fast, then high), else a standard-tier override that needs a tenant, with
 * a copy of the role's standard route's steps.
 */
export function ocrNewRoute(draft: OcrRoutesDraft, role: OcrRouteRole): OcrRouteDraft {
  const own = draft.routes.filter((route) => route.role === role);
  const taken = new Set(own.filter((route) => !route.tenant.trim()).map((route) => route.tier));
  const tier = (["standard", "fast", "high"] as const).find((candidate) => !taken.has(candidate)) ?? "standard";
  const base = own.find((route) => route.tier === "standard" && !route.tenant.trim()) ?? own[0];
  const steps = base ? base.steps.map((step) => ({ ...step, id: newId("step") })) : [ocrNewStep(undefined, role)];
  return { id: newId("route"), role, tier, tenant: "", mode: base && tier !== "standard" ? base.mode : "cascade", steps };
}

/** `list` with the item at `index` moved by `by` places. */
export function ocrMoved<T>(list: T[], index: number, by: -1 | 1): T[] {
  const target = index + by;
  if (target < 0 || target >= list.length) return list;
  const next = [...list];
  const [item] = next.splice(index, 1);
  next.splice(target, 0, item);
  return next;
}
