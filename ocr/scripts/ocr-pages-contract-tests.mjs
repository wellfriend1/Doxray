// Wellfriend OCR browser pages (/dashboard/ocr, docs/ocr/architecture.md §14):
// the pages never name a model or provider, they are built from the shared
// primitives only, every OCR API call they make is a route the Rust crate
// serves and the edge forwards, every write carries an Idempotency-Key, and
// every API error code has a plain-language message.
import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (file) => readFileSync(path.join(root, file), "utf8");

function filesBelow(dir) {
  const absolute = path.join(root, dir);
  if (!existsSync(absolute)) return [];
  return readdirSync(absolute).flatMap((name) => {
    const entry = path.posix.join(dir, name);
    return statSync(path.join(root, entry)).isDirectory() ? filesBelow(entry) : /\.tsx?$/.test(name) ? [entry] : [];
  });
}

const OCR_SOURCES = ["src/app/dashboard/ocr", "src/components/dashboard/ocr", "src/lib/ocr"].flatMap(filesBelow);
const CRATE = "services/wellfriend-core-rs/crates/wf-ocr/src";

/** A route path with every parameter as `{}`, so `{id}` and `${id(jobId)}` compare equal. */
const shape = (path) => path.replace(/\$?\{[^}]+\}/g, "{}");

/** Source without its comments: block comments, JSX comments and whole-line `//` comments. */
const withoutComments = (source) => source.replace(/\/\*[\s\S]*?\*\//g, "").replace(/^\s*\/\/.*$/gm, "");

/** `ROUTES` of the wf-ocr crate: path shape → methods. */
function crateRoutes() {
  const source = read(`${CRATE}/lib.rs`);
  const block = source.slice(source.indexOf("pub const ROUTES"), source.indexOf("];", source.indexOf("pub const ROUTES")));
  return new Map([...block.matchAll(/\(\s*"([^"]+)",\s*&\[([^\]]*)\],?\s*\)/g)].map((match) => [shape(match[1]), [...match[2].matchAll(/"([A-Z]+)"/g)].map((method) => method[1])]));
}

/**
 * The OCR calls of the browser client: `ocrRequest("METHOD", "/api/ocr/v1/…")`, or `ocrUrl("GET", …)` for a URL
 * the browser loads itself (the page image), with each `${…}` as `{}`.
 */
function clientCalls() {
  const source = read("src/lib/ocr/api.ts");
  return [...source.matchAll(/ocr(?:Request<[^>]*>|Request|Response|Url)\("(GET|POST|PATCH|DELETE)",\s*[`"](\/api\/ocr\/v1[^`"]*)[`"]([^;]*)/g)].map((match) => ({
    method: match[1],
    path: shape(match[2]),
    rest: match[3],
  }));
}

test("the OCR pages exist and every one has a loading frame", () => {
  const frames = read("src/components/dashboard/page-frame.ts");
  for (const [route, file] of [
    ["/dashboard/ocr", "src/app/dashboard/ocr/page.tsx"],
    ["/dashboard/ocr/jobs/*", "src/app/dashboard/ocr/jobs/[jobId]/page.tsx"],
    ["/dashboard/ocr/templates", "src/app/dashboard/ocr/templates/page.tsx"],
    ["/dashboard/ocr/usage", "src/app/dashboard/ocr/usage/page.tsx"],
    ["/dashboard/ocr/keys", "src/app/dashboard/ocr/keys/page.tsx"],
    ["/dashboard/ocr/webhooks", "src/app/dashboard/ocr/webhooks/page.tsx"],
  ]) {
    assert.ok(existsSync(path.join(root, file)), file);
    assert.ok(frames.includes(`"${route}": {`), `${route} has a DASHBOARD_ROUTE_FRAMES entry`);
    assert.doesNotMatch(read(file), /^"use client"/, `${file} stays a server page shell`);
  }
});

test("OCR pages never name a model or provider", () => {
  const crate = read(`${CRATE}/lib.rs`);
  const forbidden = [...crate.slice(crate.indexOf("pub const FORBIDDEN_NAMES"), crate.indexOf("];", crate.indexOf("pub const FORBIDDEN_NAMES"))).matchAll(/"([^"]+)"/g)].map((match) => match[1]);
  assert.ok(forbidden.length >= 10, "FORBIDDEN_NAMES is read from the crate");
  const hits = [];
  for (const file of OCR_SOURCES) {
    const text = read(file).toLowerCase();
    for (const name of forbidden) if (text.includes(name)) hits.push(`${file}: ${name}`);
  }
  assert.deepEqual(hits, []);
  // Format labels describe the file, never the product it imitates.
  const formats = read("src/lib/ocr/formats.ts");
  const copy = [...formats.matchAll(/(?:label|description): "([^"]+)"/g)].map((match) => match[1].toLowerCase());
  assert.ok(copy.length >= 24);
  for (const text of copy) assert.doesNotMatch(text, /textract|google|amazon|aws|azure|microsoft/, text);
  // The engine is shown only as Wellfriend OCR and its versions.
  assert.match(read("src/components/dashboard/ocr/ocr-nav.tsx"), /withAvailabilityLabel\("Wellfriend OCR", "ocr"\)/);
});

test("OCR pages use the shared primitives only", () => {
  const violations = [];
  for (const file of OCR_SOURCES.filter((name) => name.endsWith(".tsx"))) {
    const source = read(file);
    for (const [pattern, rule] of [
      [/<select\b/, "native select"],
      [/<(?:input|button|textarea)\b/, "raw control"],
      [/\bfetch\s*\(/, "fetch in TSX (use src/lib/ocr/api.ts)"],
      [/type=["'](?:date|time|datetime-local)["']/, "native date/time"],
      [/#[0-9a-fA-F]{3,8}\b|\b(?:rgb|hsl)a?\(/, "hard-coded colour"],
      [/(?:shellClassName|triggerClassName|inputClassName|contentClassName)=/, "control geometry override"],
    ]) if (pattern.test(source)) violations.push(`${file}: ${rule}`);
  }
  assert.deepEqual(violations, []);
  const all = OCR_SOURCES.map(read).join("\n");
  // Update (QF-2830): the OCR pages are one section page (header, tabs and loading states from the shared shell).
  for (const primitive of ["DocumentDropzone", "PremiumSelect", "Segmented", "ListFilterBar", "ResponsiveDataSurface", "PendingAction", "SectionContentSkeleton", "SectionPage", "SectionPageSection", "SummaryStrip", "WorkPanel", "EmptyState", "AlertDialog", "Textarea"]) {
    assert.match(all, new RegExp(`<${primitive}\\b`), `${primitive} is used`);
  }
});

test("every OCR API call is a route wf-ocr serves and the edge forwards", () => {
  const routes = crateRoutes();
  const edge = JSON.parse(read("infra/core-rs/edge-rust-api-routes.json")).routes;
  const calls = clientCalls();
  assert.ok(calls.length >= 12, "the client's calls are found");
  for (const call of calls) {
    assert.ok(routes.get(call.path)?.includes(call.method), `${call.method} ${call.path} is in wf-ocr ROUTES`);
    assert.ok(edge.find((route) => shape(route.path) === call.path)?.methods.includes(call.method), `${call.method} ${call.path} is in edge-rust-api-routes.json`);
    // Every write carries an Idempotency-Key (required by the API on writes).
    if (call.method !== "GET") assert.match(call.rest, /idempotencyKey/, `${call.method} ${call.path} passes an Idempotency-Key`);
  }
  const api = read("src/lib/ocr/api.ts");
  assert.match(api, /if \(method !== "GET" && !init\.idempotencyKey\) throw new Error/);
  assert.match(api, /headers\["Idempotency-Key"\] = init\.idempotencyKey/);
  // No OCR path is called from anywhere but the client's checked calls.
  const literals = (source) => [...source.matchAll(/["'`]\/api\/ocr\/v1/g)].length;
  assert.equal(literals(api), calls.length, "every /api/ocr/v1 path in api.ts is one checked call");
  for (const file of [...OCR_SOURCES.filter((name) => name !== "src/lib/ocr/api.ts"), "src/lib/page-data/dashboard.ts"]) {
    assert.equal(literals(read(file)), 0, `${file} calls OCR through src/lib/ocr/api.ts`);
  }
});

test("every OCR API error code has a plain-language message", () => {
  const errors = read("src/lib/ocr/errors.ts");
  const handled = new Set([...errors.matchAll(/case "([a-z_]+)":/g)].map((match) => match[1]));
  const apiCodes = [...read(`${CRATE}/error.rs`).matchAll(/ApiCode::\w+ => "([a-z_]+)"/g)].map((match) => match[1]);
  const engineCodes = [...read("services/wellfriend-ocr-rs/crates/ocr-core/src/lib.rs").matchAll(/OcrErrorCode::\w+ => "([a-z_]+)"/g)].map((match) => match[1]);
  assert.ok(apiCodes.length >= 12 && engineCodes.length >= 13);
  const missing = [...new Set([...apiCodes, ...engineCodes])].filter((code) => !handled.has(code));
  assert.deepEqual(missing, []);
  // The feature flag's 404 reads as "not available yet", not as a missing record.
  assert.match(errors, /OCR_UNAVAILABLE_MESSAGE = "OCR is not available yet\."/);
  assert.match(errors, /error\.status === 404 && !RECORD_NOT_FOUND\.has\(error\.code\)/);
});

test("the sidebar shows OCR as a Beta item only while the OCR API answers", () => {
  const sidebar = read("src/components/layout/sidebar.tsx");
  assert.match(sidebar, /label: "OCR", href: "\/dashboard\/ocr", capability: "ocr", badge: availabilityBadge\(capabilityAvailability\("ocr"\)\)/);
  // The owner's decision of 2026-11-02: OCR is Beta in the UI, from the one availability source.
  assert.match(read("src/lib/product-availability.ts"), /ocr: "beta"/);
  const capabilities = read("src/lib/page-data/dashboard.ts");
  assert.match(capabilities, /ocrAvailable\(read\),/);
  assert.match(capabilities, /return ocr \? \[\.\.\.allowed, OCR_NAV_CAPABILITY\] : allowed;/);
  assert.match(read("src/lib/ocr/api.ts"), /ocrRequest<\{ ok\?: boolean; degraded\?: boolean \}>\("GET", "\/api\/ocr\/v1\/health", read\)/);
});

test("secrets are shown once and the PDF password is never kept", () => {
  const reveal = read("src/components/dashboard/ocr/ocr-secret-reveal.tsx");
  assert.match(reveal, /shown only once/);
  // OCR keeps nothing in the browser: the job list is the API's (`GET /jobs`).
  for (const file of OCR_SOURCES) assert.doesNotMatch(read(file), /localStorage|sessionStorage|indexedDB/, file);
  const upload = read("src/components/dashboard/ocr/use-ocr-upload.ts");
  assert.match(upload, /const sentPassword = password;\s*setPasswordState\(""\);/);
  assert.match(read("src/components/dashboard/ocr/use-ocr-recent-jobs.ts"), /listOcrJobs\(/);
  assert.match(read("src/lib/ocr/api.ts"), /ocrRequest<OcrJobList>\("GET", "\/api\/ocr\/v1\/jobs"/);
});

test("the templates page creates templates in plain English or as questions, follows each build and deletes", () => {
  // The page sits in the OCR section nav, between Upload and Pages.
  const nav = read("src/components/dashboard/ocr/ocr-nav.tsx");
  assert.match(nav, /\{ id: "upload", label: "Upload", href: "\/dashboard\/ocr" \},\s*\{ id: "history", label: "History", href: "\/dashboard\/ocr\/history" \},\s*\{ id: "templates", label: "Templates", href: "\/dashboard\/ocr\/templates" \}/);
  assert.match(read("src/app/dashboard/ocr/templates/page.tsx"), /<OcrTemplatesView refreshKey=\{pageRenderKey\(\)\} \/>/);
  // The client: list, read one, create without waiting (201 ready / 202 building), delete.
  const api = read("src/lib/ocr/api.ts");
  assert.match(api, /ocrRequest<OcrTemplate>\("GET", `\/api\/ocr\/v1\/templates\/\$\{id\(templateId\)\}`, read\)/);
  assert.match(api, /ocrRequest<OcrTemplate>\("POST", "\/api\/ocr\/v1\/templates", \{ json: input, query: \{ wait: "false" \}, idempotencyKey \}\)/);
  assert.match(api, /ocrRequest<OcrTemplate>\("DELETE", `\/api\/ocr\/v1\/templates\/\$\{id\(templateId\)\}`, \{ idempotencyKey \}\)/);
  assert.match(api, /export type OcrTemplateStatus = "building" \| "ready" \| "failed";/);
  // QF-3422: a template drawn on a sample is created as a schema; described and question templates stay.
  assert.match(api, /export type OcrTemplateInput = \{ name: string; schema: Record<string, unknown> \} \| \{ name: string; description: string \} \| \{ name: string; queries: string\[\] \};/);
  // A building template is read again until it is ready or failed; leaving the page stops it.
  const hook = read("src/components/dashboard/ocr/use-ocr-templates.ts");
  assert.match(hook, /template\.status === "building"/);
  assert.match(hook, /getOcrTemplate\(templateId, \{ signal: controller\.signal \}\)/);
  assert.match(hook, /return \(\) => \{\s*controller\.abort\(\);\s*if \(timer\) clearTimeout\(timer\);/);
  assert.match(hook, /export const OCR_TEMPLATE_LIMITS = \{ name: 80, description: 2_000, queries: 30, query: 200, templates: 200 \}/);
  // The limits match the API's.
  const crate = read(`${CRATE}/templates.rs`);
  assert.match(crate, /const MAX_NAME_CHARS: usize = 80;/);
  assert.match(crate, /pub const MAX_DESCRIPTION_CHARS: usize = 2_000;/);
  assert.match(crate, /const MAX_QUERIES: usize = 30;/);
  assert.match(crate, /pub const MAX_TEMPLATES: i64 = 200;/);
  // Each status is shown, and a failed build is explained in plain words from the catalogue.
  const view = read("src/components/dashboard/ocr/ocr-templates-view.tsx");
  for (const label of [">Building<", ">Failed<", ">Ready<"]) assert.ok(view.includes(label), label);
  assert.match(view, /ocrTemplateBuildMessage\(template\.error\)/);
  assert.match(view, /<Segmented<OcrTemplateKind>\s+semantics="radio"/);
  assert.match(view, /role="status" aria-live="polite"/);
  const errors = read("src/lib/ocr/errors.ts");
  const build = errors.slice(errors.indexOf("export function ocrTemplateBuildMessage"));
  for (const code of ["schema_invalid", "content_refused", "engine_busy"]) assert.match(build, new RegExp(`case "${code}":`), code);
  assert.match(build, /error\?\.reason/);
  // The schema's two shapes (JSON Schema properties, the builder's fields list) both list their fields.
  const document = read("src/lib/ocr/document.ts");
  assert.match(document, /isRecord\(value\.properties\)/);
  assert.match(document, /Array\.isArray\(value\.fields\)/);
  // The upload form offers only ready templates, through the shared picker, and can start with one chosen.
  const upload = read("src/components/dashboard/ocr/use-ocr-upload.ts");
  assert.match(upload, /return \(template\.status \?\? "ready"\) === "ready";/);
  assert.match(upload, /list\.data\.filter\(ocrTemplateUsable\)/);
  assert.match(read("src/components/dashboard/ocr/ocr-upload-form.tsx"), /<PremiumSelect\s+label="Template"/);
  assert.match(read("src/app/dashboard/ocr/page.tsx"), /templateId=\{templateId\}/);
});

test("the Extract review saves many corrections in one all-or-none request and keeps them when one is refused", () => {
  const api = read("src/lib/ocr/api.ts");
  // One PATCH carries every edit (`{ edits: [...] }`), each naming its document.
  assert.match(api, /ocrRequest<OcrFieldEditsResult>\("PATCH", `\/api\/ocr\/v1\/jobs\/\$\{id\(jobId\)\}\/documents\/\$\{edits\[0\]\?\.document \?\? 0\}\/fields`, \{ json: \{ edits \}, idempotencyKey \}\)/);
  assert.match(api, /export type OcrFieldEdit = \{ document: number; line_item\?: number; field: string; value: string \| boolean \| null \};/);
  // The refused edit's position (`edit`) and document come from the error envelope, as the crate sends them.
  assert.match(api, /this\.edit = number\("edit"\);/);
  assert.match(api, /this\.document = number\("document"\);/);
  const edits = read(`${CRATE}/edits.rs`);
  assert.match(edits, /refused = refused\.with\("edit", position\);/);
  assert.match(edits, /"object": "ocr\.document_edits"/);
  // The review stages changes and saves them together; there is no per-value save left.
  const review = read("src/components/dashboard/ocr/ocr-review.tsx");
  assert.doesNotMatch(review, /correctOcrFields/);
  assert.equal([...review.matchAll(/saveOcrFieldEdits\(/g)].length, 1, "one save call");
  const save = review.slice(review.indexOf("async function save()"), review.indexOf("function discardAll()"));
  assert.match(save, /pending\.map\(\(draft\) => \(\{\s*document: draft\.document,/);
  // Drafts are cleared only after a save succeeds (inside try, before catch) or on Discard all.
  const tryPart = save.slice(0, save.indexOf("} catch"));
  const catchPart = save.slice(save.indexOf("} catch"));
  assert.match(tryPart, /setDrafts\(new Map\(\)\);/);
  assert.doesNotMatch(catchPart, /setDrafts/, "a refusal keeps every unsaved change");
  assert.match(catchPart, /error\.edit/);
  assert.match(catchPart, /pending\[position\]/);
  assert.match(review, /Nothing was saved\./);
  assert.match(review, /your other changes are still here/);
  // The value that was read stays visible next to a correction, saved or not.
  assert.match(review, /Read as: /);
  assert.match(review, /\{draft \|\| field\.edited \? <ReadAs field=\{field\} \/> : null\}/);
  assert.match(read("src/lib/ocr/document.ts"), /original: display\(field\.value\),/);
  // Unsaved changes are not dropped silently when the page is left.
  assert.match(review, /addEventListener\("beforeunload", warn\)/);
});

test("a template can be renamed, and a failed one given questions or a schema, through PATCH /templates/{id}", () => {
  // The client sends the API's update shape: a name, questions or a schema (the API takes no description on update).
  const api = read("src/lib/ocr/api.ts");
  assert.match(api, /ocrRequest<OcrTemplate>\("PATCH", `\/api\/ocr\/v1\/templates\/\$\{id\(templateId\)\}`, \{ json: input, idempotencyKey \}\)/);
  assert.match(api, /export type OcrTemplateUpdate = \{ name\?: string; queries\?: string\[\]; schema\?: Record<string, unknown>; shaping\?: OcrShaping \| null \};/);
  const crate = read(`${CRATE}/templates.rs`);
  assert.match(crate, /!\(matches!\(k\.as_str\(\), "name" \| "schema" \| "queries" \| "shaping"\)\s*\|\| \(create && k\.as_str\(\) == "description"\)\)/, "PATCH refuses a description (and takes an output shaping)");
  assert.match(crate, /fn has_content\(body: &Value\) -> bool \{\s*body\.get\("schema"\)\.is_some\(\) \|\| body\.get\("queries"\)\.is_some\(\)/, "saving content over a failed build makes it ready");
  // The write's key belongs to the edit as typed; any change starts a new one.
  const hook = read("src/components/dashboard/ocr/use-ocr-templates.ts");
  assert.match(hook, /updateOcrTemplate\(templateId, input, intentFor\(`update:\$\{templateId\}`\)\)/);
  assert.match(hook, /editChanged: \(templateId: string\) => intents\.current\.delete\(`update:\$\{templateId\}`\)/);
  // Any template can be renamed; only a failed one offers to replace its content, as questions or a JSON schema.
  const edit = read("src/components/dashboard/ocr/ocr-template-edit.tsx");
  assert.match(edit, /const replaceable = template\.status === "failed";/);
  assert.match(edit, /<Segmented<OcrTemplateReplacement>\s+semantics="radio"/);
  assert.match(edit, /\{ queries: questions \}/);
  assert.match(edit, /\{ schema: schema\.schema \}/);
  assert.match(edit, /const refused = await control\.update\(template\.id, input\);/);
  assert.match(edit, /To describe it in plain English again, create a new template\./);
  const view = read("src/components/dashboard/ocr/ocr-templates-view.tsx");
  assert.match(view, /<OcrTemplateEdit template=\{template\} control=\{control\} onDone=\{\(\) => setMode\("view"\)\} \/>/);
  assert.match(view, /aria-label=\{`Edit \$\{template\.name\}`\}/);
});

test("a template test on a sample is an ordinary job on the first pages, and its charge is stated before it runs", () => {
  // The normal job-create path, Extract with the template, limited to the first pages; never a test-key job.
  const hook = read("src/components/dashboard/ocr/use-ocr-template-sample.ts");
  assert.match(hook, /export const OCR_SAMPLE_PAGES = 2;/);
  assert.match(hook, /return \{ mode: "extract", outputs: \["json"\], quality: "standard", template_id: templateId, pages: `1-\$\{OCR_SAMPLE_PAGES\}`, save_history: false \};/);
  // QF-5400: the sample's upload reports its bytes and stops with the test's reset.
  assert.match(hook, /createOcrJob\(file, ocrSampleOptions\(templateId\), intent\.current, null, \{ signal: controller\.signal, onUploadProgress \}\)/);
  assert.match(hook, /getOcrResultBatch\(current\.id, null, \{ signal, pageSize: OCR_SAMPLE_PAGES \}\)/);
  // Leaving the page stops following the job.
  assert.match(hook, /return \(\) => \{\s*following\.current\?\.abort\(\);/);
  // QF-3244: nothing reads an OCR page balance or free runs first; the test is billed in plan credits.
  assert.doesNotMatch(hook, /getOcrUsage|monthlyAllowance|available\.browser/);
  // The API charges a session's pages: only an `ocr_test_` key is free, and the page range limits what is counted.
  assert.match(read(`${CRATE}/jobs.rs`), /let test = caller\.test_mode\(\);/);
  assert.match(read(`${CRATE}/auth.rs`), /pub fn test_mode\(&self\) -> bool \{\s*matches!\(\s*self\.via,\s*Via::ApiKey \{\s*mode: KeyMode::Test,/);
  assert.match(read("services/wellfriend-ocr-rs/crates/ocr-worker/src/service/worker.rs"), /units\.retain\(\|u\| \{\s*ranges/);
  // The charge is stated in the copy above the action, which names it: plan credits, like any upload (QF-3240);
  // the test itself is never called free.
  const sample = read("src/components/dashboard/ocr/ocr-template-sample.tsx");
  const charge = sample.indexOf('id="ocr-template-sample-charge"');
  assert.ok(charge > 0 && charge < sample.indexOf("Run the test"), "the charge comes before the Run button");
  assert.match(sample, /It is charged like any upload\. \{OCR_BILLING_SENTENCE\}/);
  assert.match(sample, /aria-describedby="ocr-template-sample-charge"/);
  assert.match(sample, /<Badge variant="info">Test result<\/Badge>/);
  assert.match(sample, /\{pages\(state\.job\.pages\.charged\)\} charged/);
  assert.doesNotMatch(withoutComments(sample).replace(/\.pages\.free\b/g, "").replace(/\bfree runs?\b|\bfreeRuns\b|\bfreePageLimit\b/g, ""), /\bfree\b/i, "the test is never described as free");
  assert.match(read("src/components/dashboard/ocr/ocr-templates-view.tsx"), /\{template\.status === "ready" \? <OcrTemplateSample template=\{template\} \/> : null\}/);
});

test("the review shows the page beside the values, marks the selected value's box, and moves between flagged values from the keyboard", async () => {
  // Behaviour of the shared helpers (src/lib/ocr/document.ts runs under Node's type stripping).
  const ocr = await import(pathToFileURL(path.join(root, "src/lib/ocr/document.ts")).href);
  const value = (v, confidence, extra = {}) => ({ value: v, confidence, page: 1, ...extra });
  const documents = [
    { type: "invoice", type_confidence: 1, pages: [1], document_inconsistent: false, fields: { vendor: value("Acme", 0.95), total: value("10", 0.4, { box: [0.6, 0.5, 0.7, 0.52] }), date: value("2026-10-14", 0.97, { flags: ["review"] }) }, line_items: [{ amount: value("5", 0.7) }] },
    { type: "invoice", type_confidence: 1, pages: [2], document_inconsistent: false, fields: { vendor: value("Acme", 0.99), total: value("12", 0.99) } },
  ];
  const slots = ocr.ocrReviewSlots(documents);
  const ids = slots.map(ocr.ocrSlotId);
  assert.deepEqual(ids, ["ocr-value-0-f-vendor", "ocr-value-0-f-total", "ocr-value-0-f-date", "ocr-value-0-0-amount", "ocr-value-1-f-vendor", "ocr-value-1-f-total"]);
  // Flagged: under 80% confidence, or named by a failed check (`review`); in reading order, wrapping around.
  const walk = (from, direction) => ocr.ocrSlotId(ocr.ocrNextFlagged(slots, from, direction));
  assert.equal(walk(null, 1), "ocr-value-0-f-total");
  assert.equal(walk("ocr-value-0-f-total", 1), "ocr-value-0-f-date");
  assert.equal(walk("ocr-value-0-f-date", 1), "ocr-value-0-0-amount");
  assert.equal(walk("ocr-value-0-0-amount", 1), "ocr-value-0-f-total");
  assert.equal(walk("ocr-value-0-f-total", -1), "ocr-value-0-0-amount");
  assert.equal(ocr.ocrNextFlagged(ocr.ocrReviewSlots([documents[1]]), null, 1), null);
  // The value's box is kept (and only a valid page-relative one), and the page is drawn from its words' boxes.
  assert.deepEqual(slots[1].field.box, [0.6, 0.5, 0.7, 0.52]);
  assert.equal(ocr.ocrBox([0.7, 0.5, 0.6, 0.52]), null);
  assert.equal(ocr.ocrBox([0, 0, 1.2, 1]), null);
  const layout = ocr.ocrPageLayout({ page_no: 1, kind: "scanned", confidence: 1, charged: true, size: { width_px: 1000, height_px: 2000 }, blocks: [{ kind: "text", paragraphs: [{ lines: [{ words: [{ text: "Total", confidence: 1, geometry: { bbox: [0.1, 0.1, 0.2, 0.12] } }, { text: "lost", confidence: 1 }] }] }] }] });
  assert.deepEqual(layout, { ratio: 2, words: [{ text: "Total", box: [0.1, 0.1, 0.2, 0.12] }] });
  // "Apply to all": the same field of every other document whose value differs.
  assert.deepEqual(ocr.ocrApplyToAllTargets(documents, 0, "vendor", "Acme Steel").map((target) => target.document), [1]);
  assert.deepEqual(ocr.ocrApplyToAllTargets(documents, 0, "vendor", "Acme"), []);

  // The page pane: the selected value's page and box, scrolled inside the pane only, and an honest note.
  const page = read("src/components/dashboard/ocr/ocr-review-page.tsx");
  assert.match(page, /const mark = highlight && highlight\.page === pageNo \? highlight\.box : null;/);
  assert.match(page, /<PageSheet page=\{page\} highlight=\{mark\} zoomed=\{zoomed\} \/>/);
  assert.match(page, /data-ocr-highlight/);
  // The pane shows the scan: every page-image route of the crate is loaded by the client (a route wf-ocr serves and
  // the edge forwards, checked above), through the one URL helper, without the image optimizer (the API needs the session).
  const imageRoutes = [...crateRoutes().keys()].filter((route) => /image|\/pages\//.test(route));
  assert.deepEqual(imageRoutes, ["/api/ocr/v1/jobs/{}/pages/{}/image"]);
  for (const route of imageRoutes) assert.ok(clientCalls().some((call) => call.method === "GET" && call.path === route), `${route} is shown in the review`);
  assert.match(read("src/lib/ocr/api.ts"), /export function ocrPageImageUrl\(jobId: string, pageNo: number\): string \{\s*return ocrUrl\("GET", `\/api\/ocr\/v1\/jobs\/\$\{id\(jobId\)\}\/pages\//);
  assert.match(page, /src=\{ocrPageImageUrl\(jobId, page\.page_no\)\}/);
  // The result's word boxes and the selected value's box sit over the image in its own coordinate space: the frame
  // takes the image's shape (width 100%, height auto) and each box is placed in percent of it.
  const scan = page.slice(page.indexOf("function PageScan("), page.indexOf("function PageSheet("));
  assert.match(scan, /<Image\s[\s\S]*?\bunoptimized\b[\s\S]*?onError=\{onError\}[\s\S]*?className="block h-auto w-full select-none"/);
  assert.match(scan, /<div aria-hidden="true" className="pointer-events-none absolute inset-0">/);
  assert.match(scan, /style=\{placed\(word\.box\)\}/);
  assert.match(scan, /\{highlight \? <Highlight box=\{highlight\} \/> : null\}/);
  // Falling back: after the 24-hour deletion the image is not requested at all; an image that does not load (410
  // result_expired once deleted, 404 for a page without one) is replaced by the drawn page, with the not-kept wording
  // once the deletion time has passed (QF-2391); a page of cells or without a size is drawn.
  assert.match(page, /const imageState: OcrPageImageState = imagesDeleted \? "not-kept" : page && failed\.has\(page\.page_no\) \? failed\.get\(page\.page_no\) \?\? "unavailable" : size \? "shown" : "unavailable";/);
  assert.match(page, /const state: OcrPageImageState = Date\.now\(\) >= imagesExpireAt \? "not-kept" : "unavailable";/);
  assert.match(page, /\{page && size && imageState === "shown" \? \(\s*<PageScan/);
  assert.match(page, /\) : page \? \(\s*<PageSheet page=\{page\} highlight=\{mark\} zoomed=\{zoomed\} \/>/);
  assert.match(page, /data-page-image=\{imageState\}/);
  assert.match(page, /Page image not included: page images are deleted 1 hour after upload, so this view shows the page's text only/);
  const sheet = { page_no: 1, kind: "scanned", confidence: 1, charged: true, size: { width_px: 1000, height_px: 2000 } };
  assert.deepEqual(ocr.ocrPageImageSize(sheet), { width: 1000, height: 2000 });
  assert.equal(ocr.ocrPageImageSize({ ...sheet, kind: "cells" }), null);
  assert.equal(ocr.ocrPageImageSize({ ...sheet, size: undefined }), null);
  const results = read("src/components/dashboard/ocr/ocr-job-results.tsx");
  assert.match(results, /const imagesDeleted = openedAt - Date\.parse\(job\.created_at\) > OCR_PAGE_IMAGE_HOURS \* 3_600_000;/);
  assert.match(results, /const imagesExpireAt = Date\.parse\(job\.created_at\) \+ OCR_PAGE_IMAGE_HOURS \* 3_600_000;/);
  // The route keeps the same tool file keep time (QF-5950, 1 hour): it answers 410 once the inputs are due for deletion, and never caches past it.
  assert.match(read(`${CRATE}/jobs.rs`), /pub const INPUT_RETENTION_HOURS: i64 = wf_foundation::tool_retention::TOOL_FILE_HOURS;/);
  assert.match(results, /const OCR_PAGE_IMAGE_HOURS = 1;/);
  const route = read(`${CRATE}/page_image.rs`);
  assert.match(route, /job\.input_expires_at\.min\(job\.retention_expires_at\)/);
  assert.match(route, /format!\("private, max-age=\{\}", left\.clamp\(0, MAX_CACHE_SECONDS\)\)/);
  assert.match(route, /pub const EXPIRED_MESSAGE: &str = "Page images are deleted 1 hour after upload\.";/);

  // The review: every value has a page marker; N / Shift+N (never while typing) and Tab in an editor move between flagged values.
  const review = read("src/components/dashboard/ocr/ocr-review.tsx");
  assert.match(review, /data-ocr-locate=\{id\}/);
  assert.match(review, /onFocus=\{\(\) => review\.select\(slot, field\)\}/);
  assert.match(review, /typing\(event\.target\) \|\| event\.key\.toLowerCase\(\) !== "n"\) return;\s*event\.preventDefault\(\);\s*goFlagged\(event\.shiftKey \? -1 : 1\);/);
  assert.match(review, /aria-keyshortcuts="N"/);
  assert.match(review, /if \(event\.key === "Tab" && event\.target instanceof HTMLInputElement\) \{\s*event\.preventDefault\(\);\s*editing\.stage\(slot, text, field\);\s*editing\.advance\(id, event\.shiftKey \? -1 : 1\);/);
  assert.match(review, /const next = ocrNextFlagged\(slots, fromId, direction\);/);
  // "Apply to all" stages drafts in the other documents; they are saved with the rest, never on their own.
  const apply = review.slice(review.indexOf("applyToAll(slot, value) {"), review.indexOf("async function save()"));
  assert.match(apply, /ocrApplyToAllTargets\(shown, slot\.document, slot\.key, value\)/);
  assert.match(apply, /setDrafts\(/);
  assert.doesNotMatch(apply, /saveOcrFieldEdits/);
  assert.match(review, /Apply to all · \{others\}/);
  // Scrolling to a value or a mark moves its own pane, never the page's clipped frame.
  for (const source of [review, page]) assert.doesNotMatch(source, /scrollIntoView\(/);
});

test("the review's save bar stays in reach: it ends the values pane, which scrolls inside a bounded frame", () => {
  const review = read("src/components/dashboard/ocr/ocr-review.tsx");
  // The dashboard frame clips horizontal overflow with `overflow-x-hidden`, which makes `position: sticky`
  // stick to a box that never scrolls; the review therefore owns its scroll container instead.
  assert.match(read("src/components/dashboard/dashboard-shell.tsx"), /min-h-dvh min-w-0 overflow-x-hidden/);
  assert.doesNotMatch(withoutComments(review), /\bsticky\b/);
  assert.match(review, /data-ocr-review-frame\s+className=\{cn\(\s*"grid h-\[calc\(100dvh-8rem\)\] max-h-\[60rem\] min-h-\[32rem\]/);
  const pane = review.slice(review.indexOf('<section aria-label="Extracted values"'), review.indexOf("</section>", review.indexOf('<section aria-label="Extracted values"')));
  assert.match(pane, /className="flex min-h-0 min-w-0 flex-col/);
  assert.match(pane, /<div ref=\{valuesPane\} className="min-h-0 flex-1 overflow-y-auto/);
  const bar = pane.slice(pane.indexOf("data-ocr-save-bar"));
  assert.ok(pane.indexOf("data-ocr-save-bar") > pane.indexOf("{shown.map("), "the save bar follows the values, outside their scroll");
  assert.match(bar, /^data-ocr-save-bar className="grid flex-none/);
  assert.match(bar, /`Save \$\{plural\(drafts\.size, "change", "changes"\)\}`/);
  assert.match(bar, /Discard all/);
  // The save actions are not in the panel header any more (it scrolls away on a long review).
  assert.doesNotMatch(review, /<WorkPanel[^>]*action=/);
});

/** The module an import specifier names, as a repo path without extension (`@/` is `src/`). */
function importTarget(file, specifier) {
  if (specifier.startsWith("@/")) return `src/${specifier.slice(2)}`;
  if (specifier.startsWith(".")) return path.posix.normalize(path.posix.join(path.posix.dirname(file), specifier));
  return null;
}

function importSpecifiers(source) {
  return [...source.matchAll(/(?:^|\n)\s*(?:import|export)\s[^;]*?from\s*["']([^"']+)["']|import\(\s*["']([^"']+)["']\s*\)/g)].map((match) => match[1] ?? match[2]);
}

test("OCR browser modules and the credit, quota, payment and tool modules never import each other", () => {
  // docs/ocr/architecture.md §2.4.1, enforced by ESLint and checked here over every specifier (relative ones too).
  const restricted = /^src\/lib\/(?:credits(?:\.ts|\/.*|-[^/]*)?|entitlements|tool-quota|developer-api(?:\/.*)?|payments(?:\/.*)?|tools(?:\/.*)?)$/;
  const ocr = /^src\/(?:lib\/ocr|components\/dashboard\/ocr|app\/dashboard\/ocr)(?:\/.*)?$/;
  const strip = (target) => target.replace(/\.(?:ts|tsx|js|mjs)$/, "").replace(/\/index$/, "");
  const outward = [];
  for (const file of OCR_SOURCES) {
    for (const specifier of importSpecifiers(read(file))) {
      const target = importTarget(file, specifier);
      if (target && restricted.test(strip(target))) outward.push(`${file} imports ${specifier}`);
    }
  }
  assert.deepEqual(outward, []);
  const other = ["src/lib/credits", "src/lib/developer-api", "src/lib/payments", "src/lib/tools"].flatMap(filesBelow);
  for (const file of ["src/lib/credits.ts", "src/lib/entitlements.ts", "src/lib/tool-quota.ts"]) if (existsSync(path.join(root, file))) other.push(file);
  for (const name of readdirSync(path.join(root, "src/lib"))) if (/^credits-.*\.tsx?$/.test(name)) other.push(`src/lib/${name}`);
  assert.ok(other.length > 20, "the restricted modules are read");
  const inward = [];
  for (const file of other) {
    for (const specifier of importSpecifiers(read(file))) {
      const target = importTarget(file, specifier);
      if (target && ocr.test(strip(target))) inward.push(`${file} imports ${specifier}`);
    }
  }
  assert.deepEqual(inward, []);
  // The ESLint rule exists in both directions, scoped to these paths.
  const config = read("eslint.config.mjs");
  assert.match(config, /files: \["src\/lib\/ocr\/\*\*", "src\/app\/dashboard\/ocr\/\*\*", "src\/components\/dashboard\/ocr\/\*\*"\][\s\S]*?"no-restricted-imports"[\s\S]*?credits[\s\S]*?entitlements[\s\S]*?tool-quota[\s\S]*?developer-api[\s\S]*?payments[\s\S]*?tools/);
  assert.match(config, /"src\/lib\/payments\/\*\*", "src\/lib\/tools\/\*\*"\][\s\S]*?"no-restricted-imports"[\s\S]*?lib\/ocr\|components\/dashboard\/ocr\|app\/dashboard\/ocr/);
  // The helper sees a real violation (guards against a regex that matches nothing).
  assert.deepEqual(importSpecifiers('import { a } from "@/lib/payments/dodo";\nimport b from "../../lib/tools/x";'), ["@/lib/payments/dodo", "../../lib/tools/x"]);
  assert.ok(restricted.test(strip(importTarget("src/components/dashboard/ocr/x.tsx", "../../../lib/tools/x"))));
});

test("OCR is billed in plan credits: no customer screen offers an OCR plan, page pack, page balance or free OCR run (QF-3240)", async () => {
  // The owner's rule: the plans' credits cover every tool, OCR included; there is no OCR allowance or top-up product.
  for (const gone of ["src/components/dashboard/ocr/ocr-billing-panel.tsx", "src/components/dashboard/ocr/use-ocr-billing.ts", "src/lib/ocr/billing.ts"]) assert.ok(!existsSync(path.join(root, gone)), `${gone} is withdrawn`);
  const client = read("src/lib/ocr/api.ts");
  assert.doesNotMatch(client, /\/api\/ocr\/v1\/billing|\/api\/ocr\/v1\/settings|TopUp|OcrPlan/, "the browser client has no OCR checkout, plan or overflow call");
  const offer = /top-?up|page pack|browser plan|page balance|free (?:OCR )?runs?|OCR pages|pages for (?:browser jobs|API calls)|pages? of your (?:browser )?balance/i;
  for (const file of OCR_SOURCES) assert.doesNotMatch(withoutComments(read(file)), offer, file);
  // Customer surfaces outside the OCR section that talk about OCR.
  const outside = ["src/components/studio/studio-home-view.tsx", "src/components/document-editor/pdf-studio/pdf-studio-ocr.tsx", "src/components/public/public-tool/public-ocr-tool.tsx", "src/components/tool-workspace/tool-workspace.tsx", "src/app/pricing/page.tsx"];
  const ocrOffer = /OCR (?:runs (?:left|this month|a month)|pages|page balance|plan|top-?ups?)|free OCR|top-?up pages|page pack|browser plan/i;
  for (const file of outside) if (existsSync(path.join(root, file))) assert.doesNotMatch(withoutComments(read(file)), ocrOffer, file);
  assert.doesNotMatch(read("src/components/legal/legal-content-data.ts"), /OCR[^".]{0,80}(?:top-?ups?|page balance|page pack|plan pages)|OCR pages|OCR top-?ups?/i, "the legal pages describe no OCR balance or purchase");
  // One price, the shared rule, worded as the credits module words it.
  const price = await import(pathToFileURL(path.join(root, "src/lib/ocr/price.ts")).href);
  assert.equal(price.OCR_CREDIT_PRICE, "5 credits for up to 15 pages, then 3.5 credits per additional page, rounded up per job");
  assert.match(read("src/lib/credits/costs.ts"), /export const OCR_PRICE_SUMMARY = `\$\{CREDIT_COSTS\.ocrBase\} credits for up to \$\{CREDIT_COSTS\.ocrIncludedPages\} pages, then \$\{OCR_EXTRA_PAGE_CREDITS\} credits per additional page, rounded up per job`;/);
  assert.match(withoutComments(read("src/components/dashboard/ocr/ocr-usage-view.tsx")), /\{OCR_BILLING_SENTENCE\}[\s\S]{0,300}href=\{OCR_CREDITS_HREF\}/, "the usage screen says how OCR is billed and links to the credits");
  // The API sells nothing either: checkout answers 410 while credit billing is on, the production default.
  const routes = read(`${CRATE}/billing/routes.rs`);
  assert.equal((routes.match(/if config\.credit_billing \{\s*let _ = &caller;\s*return Err\(withdrawn\(\)\);/g) ?? []).length, 2, "top-ups and the plan are refused");
  assert.match(read(`${CRATE}/config.rs`), /credit_billing: true,/);
  // A refused job links to the account's credits.
  assert.match(read("src/components/dashboard/ocr/ocr-upload-form.tsx"), /upload\.failure\.code === "insufficient_credits"[\s\S]{0,200}href=\{OCR_CREDITS_HREF\}/);
  assert.match(read("src/lib/ocr/errors.ts"), /case "insufficient_credits":/);
});

test("the upload page offers only file types intake reads", () => {
  // ocr-intake lists what it does not read yet; the browser must not offer those.
  const intake = read("services/wellfriend-ocr-rs/crates/ocr-intake/src/lib.rs");
  const unsupported = intake.slice(intake.indexOf("Not yet supported"), intake.indexOf("Limits (architecture"));
  assert.ok(unsupported.length > 0, "intake states what it does not read");
  const browser = OCR_SOURCES.map(read).join("\n");
  if (/HEIC/.test(unsupported)) assert.doesNotMatch(browser, /heic|heif/i, "HEIC is rejected by intake (unsupported_file_type)");
  const accept = read("src/lib/ocr/formats.ts").match(/export const OCR_ACCEPT = "([^"]+)"/)[1].split(",");
  if (/\.msg/.test(unsupported)) assert.doesNotMatch(browser, /\.msg\b|outlook/i);
  else assert.ok(accept.includes(".msg"), "intake reads Outlook messages, so the upload page offers them");
  for (const kind of [".pdf", ".png", ".jpg", ".tiff", ".webp", ".gif", ".bmp", ".avif", ".zip"]) assert.ok(accept.includes(kind), kind);
  // The page offers every upload type intake reads and nothing else: its extensions are exactly those of
  // ocr_core::file_types::UPLOAD_TYPES, which intake (FileKind::upload_kind) and the API (upload::sniff) are pinned to.
  const types = read("services/wellfriend-ocr-rs/crates/ocr-core/src/file_types.rs");
  const table = types.slice(types.indexOf("pub const UPLOAD_TYPES"), types.indexOf("];", types.indexOf("pub const UPLOAD_TYPES")));
  const listed = [...table.matchAll(/upload\("[a-z]+", "[^"]+", &\[([^\]]*)\]\)/g)].flatMap((match) => [...match[1].matchAll(/"(\.[a-z0-9]+)"/g)].map((ext) => ext[1]));
  assert.ok(listed.length >= 18, "the upload table is read");
  assert.deepEqual(accept.filter((entry) => entry.startsWith(".")).sort(), [...listed].sort(), "OCR_ACCEPT's extensions are the upload types'");
  for (const ext of [".eml", ".csv", ".docx", ".xlsx", ".pptx"]) assert.ok(accept.includes(ext), `${ext}: intake reads it, so the page offers it`);
  assert.match(read(`${CRATE}/upload.rs`), /else if looks_like_email\(bytes\) \{\s*"message\/rfc822"\s*\} else if csv_delimiter\(bytes\)\.is_some\(\) \{\s*"text\/csv"/, "the API admits e-mail and CSV uploads");
  assert.match(read("src/components/dashboard/ocr/ocr-upload-form.tsx"), /ocrSentence\(OCR_UPLOAD_TYPES_TEXT\)/, "the dropzone says what it takes");
});

test("Cancel job stops a running job and keeps the pages already read; Delete results deletes", () => {
  // docs/ocr/architecture.md §13.2: POST /jobs/{id}/cancel releases the pages not yet done; DELETE deletes files and results.
  const routes = crateRoutes();
  assert.deepEqual(routes.get("/api/ocr/v1/jobs/{}/cancel"), ["POST"]);
  assert.deepEqual(routes.get("/api/ocr/v1/jobs/{}"), ["GET", "DELETE"]);
  const client = read("src/lib/ocr/api.ts");
  assert.match(client, /export function cancelOcrJob\(jobId: string, idempotencyKey: string\) \{\s*return ocrRequest<OcrJob>\("POST", `\/api\/ocr\/v1\/jobs\/\$\{id\(jobId\)\}\/cancel`, \{ idempotencyKey \}\);/);
  assert.match(client, /result: \{ available: boolean; expired: boolean; expires_at: string; formats: string\[\]; url: string; pending\?: boolean \}/);
  const hook = read("src/components/dashboard/ocr/use-ocr-job.ts");
  assert.match(hook, /const job = await cancelOcrJob\(jobId, cancelIntent\.current\);/);
  assert.match(hook, /const job = await deleteOcrJob\(jobId, removeIntent\.current\);/);
  // The page keeps following a canceled job until the result of its read pages is ready.
  assert.match(hook, /if \(!ocrJobFinished\(job\.status\) \|\| job\.result\.pending\) timer = window\.setTimeout/);
  const view = withoutComments(read("src/components/dashboard/ocr/ocr-job-view.tsx"));
  assert.match(view, /onClick=\{\(\) => void \(running \? control\.cancel\(\) : control\.remove\(\)\)\}/);
  assert.match(view, /const label = running \? "Cancel job" : "Delete results";/);
  assert.match(view, /Pages already read stay charged, and their results stay available to download\./);
  assert.doesNotMatch(view, /results are deleted now\./, "cancelling no longer deletes the results");
  assert.match(view, /job\.result\.pending\) return "This job was cancelled\. Preparing the results/);
  // The crate: the cancel queues the job's finalize, and the worker records a canceled job's result without finishing it.
  const lifecycle = read(`${CRATE}/lifecycle.rs`);
  assert.match(lifecycle, /pub async fn cancel\(pool: &PgPool, job_id: &str, now: NaiveDateTime\) -> Result<Canceled>/);
  assert.match(lifecycle, /ON CONFLICT \("jobId", stage, "pageNo"\) DO UPDATE SET status = 'queued', attempts = 0/);
  assert.match(lifecycle, /WHERE id = \$1 AND status = 'canceled' AND "resultKey" IS NULL AND "contentDeletedAt" IS NULL/);
  assert.match(read(`${CRATE}/jobs.rs`), /lifecycle::cancel\(&ctx\.state\.pool, &job\.id, current\)/);
  assert.match(read("services/wellfriend-ocr-rs/crates/ocr-worker/src/service/worker.rs"), /lifecycle::finish_canceled\(self\.pool\(\), &job\.id, key, now\(\)\)/);
});

test("failed pages are shown by the four public page codes of architecture §13.4", () => {
  const architecture = read("docs/ocr/architecture.md");
  const section = architecture.slice(architecture.indexOf("### 13.4 Errors"), architecture.indexOf("### 13.5"));
  const listed = section.slice(section.indexOf("Per-page failures")).match(/^- `([a-z_]+)`$/gm).map((line) => line.slice(3, -1));
  assert.deepEqual(listed, ["content_refused", "unreadable", "engine_failed", "timeout"]);
  const core = read("services/wellfriend-ocr-rs/crates/ocr-core/src/lib.rs");
  const declared = core.match(/pub const PAGE_FAILURE_CODES: \[&str; 4\] =\s*\[([^\]]+)\]/)[1].match(/"([a-z_]+)"/g).map((code) => code.slice(1, -1));
  assert.deepEqual(declared, listed, "ocr-core's public page codes are the architecture's");
  const mapping = core.slice(core.indexOf("pub fn page_failure_code(self)"), core.indexOf("pub const PAGE_FAILURE_CODES"));
  const returned = new Set([...mapping.matchAll(/=> "([a-z_]+)"/g)].map((match) => match[1]));
  assert.deepEqual([...returned].sort(), [...listed].sort(), "every engine code maps to one of them");
  const errors = read("src/lib/ocr/errors.ts");
  const pageMessages = errors.slice(errors.indexOf("export function ocrPageFailureMessage"), errors.indexOf("export function ocrTemplateBuildMessage"));
  for (const code of listed) assert.match(pageMessages, new RegExp(`case "${code}":`), `${code} has its own message`);
  for (const message of pageMessages.match(/return "[^"]+";/g)) assert.match(message, /not charged/, "a failed page says it was not charged");
  // Every place a failed page leaves the engine uses the public code.
  assert.match(read(`${CRATE}/jobs.rs`), /ocr_core::public_page_failure_code\(/);
  assert.match(read(`${CRATE}/jobs.rs`), /\.map\(OcrDocument::with_public_failure_codes\)/);
  assert.match(read("services/wellfriend-ocr-rs/crates/ocr-render/src/canonical.rs"), /&doc\.clone\(\)\.with_public_failure_codes\(\)/);
});

test("account deletion erases OCR data, and the deletion screen's forfeit warning waits for the owner's wording", async () => {
  // docs/ocr/architecture.md §15.5: the Rust erasure pass has an `ocr` step that runs wf_ocr::erasure before the User row goes.
  const steps = read("services/wellfriend-core-rs/crates/wf-runtime-workers/src/account_erasure/steps.rs");
  // QF-2764 appends the Rust-only personal_records step after ocr.
  assert.match(steps, /"api_usage_pii",[\s\S]{0,300}"ocr",[\s\S]{0,200}"personal_records",\s*\];/);
  assert.match(steps, /"ocr" => ocr\(erasure, user_id, context\)\.await,/);
  assert.match(steps, /wf_ocr::erasure::erase_account\(erasure\.pool\(\), storage, user_id, &pseudonym, now\(\)\)/);
  const erasure = read(`${CRATE}/erasure.rs`);
  assert.match(erasure, /UPDATE "OcrLedgerEntry" SET "userId" = \$2 WHERE "userId" = \$1/);
  assert.match(erasure, /UPDATE "OcrFreeGrant" SET "userId" = \$2 WHERE "userId" = \$1/, "the free grant keeps its e-mail hash");
  assert.match(read(`${CRATE}/sweepers.rs`), /jobs_purged: purge_job_metadata\(state, now\)\.await\?,/);
  // The warning: a marked placeholder that is never shown until replaced, on both deletion screens.
  const deletion = await import(pathToFileURL(path.join(root, "src/lib/ocr/deletion.ts")).href);
  assert.ok(deletion.OCR_DELETION_FORFEIT_WARNING.startsWith(deletion.OCR_OWNER_WORDING_MARKER), "OWNER: replace the OCR deletion warning in src/lib/ocr/deletion.ts");
  assert.equal(deletion.ocrDeletionForfeitWarning(), null, "the placeholder is never shown");
  assert.equal(deletion.ocrDeletionForfeitWarning("Approved words."), "Approved words.");
  const notice = read("src/components/account/ocr-deletion-forfeit-notice.tsx");
  assert.match(notice, /if \(!warning \|\| !available\) return null;/);
  assert.match(notice, /<Alert tone="warning">\{warning\}<\/Alert>/);
  for (const screen of [/* QF-3300: account-management-deletion-panel.tsx was an orphan, deleted */ "src/components/dashboard/account-closure-view.tsx"]) {
    assert.match(read(screen), /<OcrDeletionForfeitNotice \/>/, screen);
  }
});

test("the History page lists past jobs in keyset pages, searched by name on the server, with re-download and delete", () => {
  // docs/ocr/architecture.md §14.1 item 5: GET /jobs?q= (wf-ocr job_list::name_pattern), the cursor in the URL.
  assert.match(read(`${CRATE}/job_list.rs`), /"inputName" ILIKE \$5::text ESCAPE '\\'/);
  const client = read("src/lib/ocr/api.ts");
  assert.match(client, /query: \{ limit: String\(read\.limit \?\? 20\), cursor: cursor \?\? undefined, q: q \? q\.slice\(0, 200\) : undefined \}/);
  const shell = read("src/app/dashboard/ocr/history/page.tsx");
  assert.match(shell, /<OcrHistoryView refreshKey=\{pageRenderKey\(\)\} query=\{query\} cursor=/);
  assert.ok(read("src/components/dashboard/page-frame.ts").includes('"/dashboard/ocr/history": {'), "History has a loading frame");
  const view = read("src/components/dashboard/ocr/ocr-history-view.tsx");
  const hook = read("src/components/dashboard/ocr/use-ocr-history.ts");
  assert.match(view, /<ListFilterBar\s+action="\/dashboard\/ocr\/history"\s+submitLabel="Search"/, "the shared search row, executed on the server");
  assert.match(view, /<RecordCursorPager[\s\S]{0,200}nextHref=\{ocrHistoryHref\(query, list\.next_cursor\)\}/);
  assert.match(view, /<DropdownItem key=\{format\.value\} onSelect=\{\(\) => void row\.download\(format\.value\)\}>/, "re-download any format");
  assert.match(view, /<AlertDialogActionButton disabled=\{row\.removing\} onClick=\{\(\) => void row\.remove\(\)\}>/, "delete is confirmed");
  assert.match(hook, /listOcrJobs\(cursor, \{ signal, limit: OCR_HISTORY_PAGE_SIZE, q: query \}\)/);
  assert.match(hook, /intent\.current \?\?= ocrIdempotencyKey\(\);[\s\S]{0,700}deleteOcrJob\(job\.id, intent\.current\)/, "one key per delete intent");
  // A running job is canceled, keeping its read pages (§13.2); only a finished one is deleted.
  assert.match(hook, /if \(!ocrJobFinished\(job\.status\)\) \{\s*const canceled = await cancelOcrJob\(job\.id, intent\.current\);/);
  assert.doesNotMatch(view, /\.filter\(\(job\) => job\.input\.name/, "no parallel client-side search over a page");
});

test("the upload dropzone takes a pasted screenshot and a phone camera photo", () => {
  const dropzone = read("src/components/ui/document-dropzone.tsx");
  assert.match(dropzone, /pasteImages\?: boolean;/);
  assert.match(dropzone, /capture\?: "environment" \| "user";/);
  assert.match(dropzone, /window\.addEventListener\("paste", onPaste\)/);
  assert.match(dropzone, /if \(editable\(event\.target\)\) return;/, "a paste into a text field stays text");
  assert.match(dropzone, /entry\.kind === "file" && entry\.type\.startsWith\("image\/"\)/);
  assert.match(dropzone, /new File\(\[pasted\], pastedFileName\(pasted\.type\)/, "a pasted image gets its own name");
  assert.match(dropzone, /accept="image\/\*"\s+capture=\{capture\}/);
  assert.match(dropzone, /Take a photo/);
  const form = read("src/components/dashboard/ocr/ocr-upload-form.tsx");
  // QF-7193: the chosen file passes the plan-limit check first (chooseFile), then reaches upload.setFile.
  assert.match(form, /onFileSelect=\{chooseFile\}\s+invalid=\{Boolean\(sizeProblem\)\}\s+pasteImages\s+capture="environment"/);
  assert.match(form, /setSizeProblem\(null\);\n\s+upload\.setFile\(next\);/);
});

test("Read results show the page beside its text through the review's page pane", () => {
  const results = read("src/components/dashboard/ocr/ocr-job-results.tsx");
  assert.match(results, /job\.mode === "read" \? \(\s*<div className="grid min-w-0 gap-3">\s*<ReadPages/);
  assert.match(results, /<OcrReviewPage\s+jobId=\{job\.id\}[\s\S]{0,600}highlight=\{null\}[\s\S]{0,400}caption="The page as it was read; its text is beside it\."/);
  assert.match(results, /<PagePreview page=\{page\} fill \/>/);
  assert.match(read("src/components/dashboard/ocr/ocr-review-page.tsx"), /captionOverride \?\? "Select a value to see where it was read\."/);
});

test("the Pages screen charts pages used per day from GET /usage?by=day, with the exact figures in a table", async () => {
  const usage = read(`${CRATE}/usage.rs`);
  assert.match(usage, /Some\("day"\) =>/);
  assert.match(usage, /SUM\(GREATEST\(e\.pages - COALESCE\(r\.pages, 0\), 0\)\)/, "a refund lowers the day of use");
  assert.match(read("src/lib/ocr/api.ts"), /query: \{ by: "day", days: String\(days\) \}/);
  const chart = read("src/components/dashboard/ocr/ocr-usage-chart.tsx");
  assert.match(chart, /<Segmented<Window> semantics="radio" ariaLabel="Period"/);
  assert.match(chart, /<ResponsiveDataSurface[\s\S]{0,80}columns=\{\["Day \(UTC\)", "Browser", "API", "Total"\]\}/, "every value is in a table, not only in the bars");
  assert.match(chart, /bg-\[var\(--text-brand\)\]/, "the bars use the brand token");
  assert.doesNotMatch(chart, /recharts|chart\.js|d3|<canvas|requestAnimationFrame/i, "no chart library, canvas or animation");
  assert.match(read("src/components/dashboard/ocr/ocr-usage-view.tsx"), /<OcrUsageChart \/>/);
  const helpers = await import(pathToFileURL(path.join(root, "src/lib/ocr/usage.ts")).href);
  const days = [{ date: "2026-10-29", browser: 0, api: 0, total: 0 }, { date: "2026-10-30", browser: 1, api: 0, total: 1 }, { date: "2026-10-31", browser: 150, api: 50, total: 200 }];
  assert.deepEqual(helpers.ocrUsageBarHeights(days), [0, 2, 100], "an empty day has no bar, a small one stays visible");
  assert.deepEqual(helpers.ocrUsageBarHeights([days[0]]), [0]);
  assert.equal(helpers.ocrUsageDayLabel("2026-10-31"), "31 Oct");
});

test("the upload page states the pages read this month and the upload cap from GET /usage, billed in plan credits (QF-3244)", async () => {
  const usage = read(`${CRATE}/usage.rs`);
  // While OCR is billed in credits, GET /usage has no page balance, bucket, overflow switch or free run.
  assert.match(usage, /if config\.credit_billing \{[\s\S]{0,600}"billing": crate::credits::CREDIT_BILLING,\s*"pages_used_this_month": used_this_month,\s*"upload": \{ "maxBytes": caller\.max_upload_bytes\(config\.limits\.max_upload_bytes\) \},/);
  const allowance = read(`${CRATE}/allowance.rs`);
  // QF-5913: the browser cap is the FREE plan's limit from the one plan table.
  assert.match(allowance, /pub fn browser_max_upload_bytes\(\) -> usize \{\n    usize::try_from\(wf_foundation::upload_limits::plan_max_file_bytes\("FREE"\)\)/);
  const api = read("src/lib/ocr/api.ts");
  assert.match(api, /billing\?: "credits";\s+pages_used_this_month: number;\s+\/\*\*[^*]*\*\/\s+upload: \{ maxBytes: number \};/, "the type mirrors the Rust response");
  assert.doesNotMatch(api, /OcrMonthlyAllowance|monthlyAllowance/);
  const form = read("src/components/dashboard/ocr/ocr-upload-form.tsx");
  assert.match(form, /const maxMb = maxBytes \? ocrUploadLimitMb\(maxBytes\) : OCR_MAX_FILE_MB;/);
  assert.match(form, /up to \$\{maxMb\} MB/);
  const view = read("src/components/dashboard/ocr/ocr-upload-view.tsx");
  assert.match(view, /`\$\{OCR_BILLING_SENTENCE\} Blank and failed pages are never charged\.`/, "the Run OCR line says OCR is billed in plan credits (QF-3240)");
  // Signed in, the cap is the account's (GET /usage); a guest on the public /tools/ocr page has the guest cap.
  assert.match(view, /<OcrUploadForm upload=\{upload\} maxBytes=\{guest\?\.maxBytes \?\? usage\?\.upload\?\.maxBytes \?\? null\} \/>/);
  const helpers = await import(pathToFileURL(path.join(root, "src/lib/ocr/usage.ts")).href);
  assert.equal(helpers.ocrUploadLimitMb(50 * 1024 * 1024), 50);
});

test("the Keys page gives quick-start code that names only Wellfriend OCR and reads the key from the environment", async () => {
  const { ocrKeySnippet } = await import(pathToFileURL(path.join(root, "src/lib/ocr/snippets.ts")).href);
  const crate = read(`${CRATE}/lib.rs`);
  const forbidden = [...crate.slice(crate.indexOf("pub const FORBIDDEN_NAMES"), crate.indexOf("];", crate.indexOf("pub const FORBIDDEN_NAMES"))).matchAll(/"([^"]+)"/g)].map((match) => match[1]);
  const routes = crateRoutes();
  for (const language of ["curl", "python", "node"]) {
    const code = ocrKeySnippet(language, "https://wellfriend.dev/");
    for (const name of forbidden) assert.ok(!code.toLowerCase().includes(name), `${language} names ${name}`);
    assert.match(code, /WELLFRIEND_OCR_KEY/, `${language} reads the key from the environment`);
    assert.match(code, /Idempotency-Key/, `${language} sends an Idempotency-Key with the upload`);
    assert.doesNotMatch(code, /ocr_(?:live|test)_[A-Za-z0-9]/, "no key is written into the example");
    assert.ok(code.includes("https://wellfriend.dev/api/ocr/v1"), `${language} uses the page's own origin`);
    // Every path the example calls (after `base`/`BASE`, or the curl URL) is one wf-ocr serves.
    const paths = [...code.matchAll(/(?:\/api\/ocr\/v1|\{BASE\}|\{base\})(\/jobs(?:\/(?:JOB_ID|\$\{job\.id\}|\{job\['id'\]\}))?(?:\/result)?)/g)].map((match) => match[1]);
    assert.deepEqual([...new Set(paths.map((used) => used.replace(/\/(?:JOB_ID|\$\{job\.id\}|\{job\['id'\]\})/, "/{id}")))], ["/jobs", "/jobs/{id}", "/jobs/{id}/result"], `${language}: start, follow, fetch`);
    for (const used of paths) {
      const pathShape = shape(`/api/ocr/v1${used.replace(/\/(?:JOB_ID|\$\{job\.id\}|\{job\['id'\]\})/, "/{id}")}`);
      assert.ok(routes.has(pathShape), `${language}: ${pathShape} is served`);
    }
  }
  assert.match(read("src/components/dashboard/ocr/ocr-keys-view.tsx"), /<OcrKeySnippets \/>/);
});

test("a degraded engine shows a banner on every OCR page, from GET /health that the workers' circuit breakers drive", () => {
  assert.match(read(`${CRATE}/lib.rs`), /"degraded": degraded/);
  const monitoring = read(`${CRATE}/monitoring.rs`);
  assert.match(monitoring, /WHERE degraded AND \{\}\)"#,\s*fresh_report\(\)/, "a stale report is ignored");
  assert.match(monitoring, /"reportedAt" > \{\} - make_interval\(secs => \{STATUS_FRESH_SECONDS\}\)"#,\s*crate::queue::DB_NOW/, "freshness is judged on the database clock");
  const worker = read("services/wellfriend-ocr-rs/crates/ocr-worker/src/service/worker.rs");
  assert.match(worker, /let degraded = self\.engine\.open_circuits\(\) > 0 \|\| self\.paused\(\);/);
  assert.match(read("services/wellfriend-ocr-rs/crates/ocr-models/src/engine.rs"), /state\(now\) != BreakerState::Closed/);
  const nav = read("src/components/dashboard/ocr/ocr-nav.tsx");
  assert.match(nav, /getOcrHealth\(\{ signal: controller\.signal \}\)\.then\(\s*\(health\) => setDegraded\(health\.degraded\)/);
  assert.match(nav, /tabsLabel="OCR sections"\s+notice=\{<OcrDegradedBanner \/>\}/, "under the OCR tabs of every page (QF-2830: the section page's notice slot)");
  assert.match(read("src/lib/ocr/api.ts"), /degraded: health\.ok === true && health\.degraded === true/);
});

test("a line-item column is remapped across every document from its header, undoably, without changing the template", async () => {
  // docs/ocr/architecture.md §14.2 "Fix a column mapping once" (wf-ocr edits::remap_line_items).
  const edits = read(`${CRATE}/edits.rs`);
  assert.match(edits, /if entry\.contains_key\("remap"\) \{\s*request\.remaps\.push\(parse_remap\(entry, position\)\?\);/);
  assert.match(edits, /pub fn remap_line_items\(/);
  assert.match(read("src/lib/ocr/api.ts"), /\{ json: \{ edits: \[remap\] \}, idempotencyKey \}/);
  const remap = read("src/components/dashboard/ocr/ocr-column-remap.tsx");
  assert.match(remap, /OCR_REMAP_TEMPLATE_NOTE = "Your template is not changed: later jobs map their columns as before\."/);
  assert.match(remap, /\{ remap: \{ from: column, to \}, scope: "line_items" \}/);
  assert.match(remap, /\{ remap: \{ from: done\.from, to: done\.to \}, scope: "line_items", undo: true \}/);
  assert.match(remap, /<PremiumSelect\s+label="Move the values to"/);
  assert.match(remap, /if \(!intent\.current \|\| intent\.current\.to !== to\) intent\.current = \{ to, key: ocrIdempotencyKey\(\) \};/, "a new target is a new intent");
  const review = read("src/components/dashboard/ocr/ocr-review.tsx");
  assert.match(review, /headers=\{items\.columns\.map\(\(column\) => \(\s*<OcrColumnRemapButton/, "the control sits on each line-item column");
  assert.match(review, /drafts\.size > 0 \? "Save or discard your other changes first\."/, "a remap never mixes with unsaved corrections");
  assert.match(review, /Save or discard them before moving a column\./, "the reason is stated as text");
  assert.match(review, /\$\{moved\} \$\{OCR_REMAP_TEMPLATE_NOTE\}/);
  assert.match(review, /Undo the move/);
  const ocr = await import(pathToFileURL(path.join(root, "src/lib/ocr/document.ts")).href);
  const documents = [
    { type: "invoice", type_confidence: 1, pages: [1], document_inconsistent: false, fields: {}, line_items: [{ description: { value: "Bolts" }, unit: { value: "7318" } }, { description: { value: "Nuts" }, unit: { value: null } }] },
    { type: "invoice", type_confidence: 1, pages: [2], document_inconsistent: false, fields: {}, line_items: [{ description: { value: "Washers" }, unit: { value: "7320", edited_value: "7321" }, hsn_sac: { value: null } }] },
    { type: "receipt", type_confidence: 1, pages: [3], document_inconsistent: false, fields: {} },
  ];
  assert.deepEqual(ocr.ocrLineItemColumns(documents), ["description", "unit", "hsn_sac"]);
  assert.deepEqual(ocr.ocrRemapReach(documents, "unit"), { rows: 2, documents: 2 }, "an empty value has nothing to move");
  assert.deepEqual(ocr.ocrRemapReach(documents, "hsn_sac"), { rows: 0, documents: 0 });
});

test("model calls are recorded and read on the private Admin host only, behind the owner gate (§7.1, §17.4)", () => {
  const worker = read("services/wellfriend-ocr-rs/crates/ocr-worker/src/service/worker.rs");
  assert.match(worker, /call_log::logged\(\s*log\.clone\(\),\s*ocr_store::scoped\(/, "every page's calls are logged");
  assert.match(worker, /self\.record_calls\(&job\.user_id, Some\(&job\.id\), None, &log, Some\(&document\)\)/, "each extracted document's outcome rides on its extract call");
  assert.match(read("services/wellfriend-ocr-rs/crates/ocr-pipeline/src/calls.rs"), /ocr_models::call_log::record\(role, step, 0, &outcome\);/, "explicit steps are recorded too");
  const admin = read("services/wellfriend-core-rs/crates/wf-admin/src/ocr_monitoring.rs");
  assert.match(admin, /match require_new_admin_owner\(&ctx\)\.await \{/);
  assert.match(admin, /if !wf_ocr::OcrConfig::from_env\(\)\.enabled \{\s*return empty\(StatusCode::NOT_FOUND\);/, "not found while OCR is off");
  const alias = JSON.parse(read("services/wellfriend-core-rs/crates/wf-page-data/routes.json")).routes.find((route) => route.path === "/api/admin/page-data/admin/pages/ocr/monitoring");
  assert.deepEqual([alias?.gate, alias?.target], ["admin-owner", "/internal/core-rs/admin/pages/ocr/monitoring"]);
  // QF-7100: the private Admin host admits every OCR page from the one list its tabs read.
  assert.match(read("src/lib/retired-portal-frontends.ts"), /\|\| isOcrAdminPage\(pathname\)\)\) return false;/);
  const ocrPages = read("src/lib/ocr/admin-pages.ts");
  for (const href of ["/admin/operations/ocr", "/admin/operations/ocr/models", "/admin/operations/ocr/routes", "/admin/operations/ocr/spend-reviews"]) assert.ok(ocrPages.includes(`href: "${href}"`), href);
  assert.match(read("src/components/ocr-admin/ocr-admin-tabs.tsx"), /tabs=\{OCR_ADMIN_PAGES\.map\(/);
  const view = read("src/components/ocr-admin/monitoring-view.tsx");
  assert.match(view, /usePageData\(\(signal\) => ocrMonitoringPage\(days, \{ signal \}\), `ocr-monitoring:\$\{days\}`, refreshKey, "admin"\)/);
  for (const figure of ["Check pass", "Repair", "Fallback", "Refusal", "Avg confidence", "Cost / page"]) assert.ok(view.includes(`"${figure}"`), figure);
  // Model keys are internal: no dashboard (customer) module reads the monitoring page.
  for (const file of OCR_SOURCES) assert.doesNotMatch(read(file), /ocr-admin|ocrMonitoringPage|OcrModelCall/, file);
});

test("the Admin route editor edits each route as a form, with the registered models, typed step settings and every problem at its field, beside the JSON view", async () => {
  // docs/ocr/architecture.md §7.1; QF-2401's open item (the editor edited the whole table as JSON only).
  const draft = await import(pathToFileURL(path.join(root, "src/components/ocr-admin/route-draft.ts")).href);
  const routing = read("services/wellfriend-ocr-rs/crates/ocr-core/src/routing.rs");
  const structFields = (name) => {
    const block = routing.slice(routing.indexOf(`pub struct ${name} {`), routing.indexOf("\n}", routing.indexOf(`pub struct ${name} {`)));
    return [...block.matchAll(/^\s+pub (\w+):/gm)].map((match) => match[1]);
  };
  const variants = (name) => {
    const block = routing.slice(routing.indexOf(`pub enum ${name} {`), routing.indexOf("\n}", routing.indexOf(`pub enum ${name} {`)));
    return [...block.matchAll(/^\s+(?:#\[default\]\s+)?([A-Z]\w*),/gm)].map((match) => match[1].replace(/(?<!^)([A-Z])/g, "_$1").toLowerCase());
  };
  // The form edits exactly the engine's fields and values, every optional step setting included.
  assert.deepEqual([...draft.OCR_STEP_FIELDS], structFields("RouteStep"));
  assert.deepEqual([...draft.OCR_ROUTE_FIELDS], structFields("Route"));
  assert.deepEqual([...draft.OCR_ROUTE_ROLES], variants("Role"));
  assert.deepEqual([...draft.OCR_ROUTE_TIERS], variants("QualityTier"));
  assert.deepEqual([...draft.OCR_ROUTE_MODES], variants("RouteMode"));
  assert.deepEqual([...draft.OCR_STEP_EFFORTS], variants("Effort"));
  assert.deepEqual([...draft.OCR_STEP_THINKING], variants("Thinking"));
  assert.match(routing, /the pipeline's default, 12\)/, "the form's default tile height is the pipeline's");
  assert.equal(draft.OCR_DEFAULT_TILE_MIN_TEXT_HEIGHT_PX, 12);
  // A table goes through the form unchanged, in the engine's field order.
  const step = { model: "anthropic/claude-haiku-5-5", effort: "low", thinking: "off", max_output_tokens: 4000, image_long_edge: 1568, prompt_version: "transcribe-v1" };
  const config = { version: 1, routes: [
    { role: "transcribe", tier: "standard", mode: "cascade", steps: [step, { model: step.model, effort: "medium", thinking: "adaptive", max_output_tokens: 8000, image_long_edge: 1280, tile_min_text_height_px: 10.5, prompt_version: "transcribe-v2" }, { ...step, model: "mock/haiku", shadow: { sample_rate: 0.05 } }] },
    { role: "transcribe", tier: "high", tenant: "user_1", mode: "ensemble", steps: [step, { ...step, image_long_edge: 1280 }] },
  ] };
  const read1 = draft.ocrRoutesDraftOf(config);
  assert.equal(read1.ok, true);
  assert.equal(JSON.stringify(draft.ocrRouteConfigOf(read1.draft).config), JSON.stringify(config));
  assert.deepEqual(draft.ocrRouteConfigOf(read1.draft).problems, []);
  // What the form cannot show stays in the JSON view, and is said.
  const typo = structuredClone(config);
  typo.routes[0].steps[0].shadw = { sample_rate: 0.1 };
  assert.match(draft.ocrRoutesDraftOf(typo).problem, /fields the form does not edit: shadw\. Fix it in the Advanced \(JSON\) view\./);
  assert.equal(draft.ocrRoutesDraftOf({ version: 1, routes: [{ role: "summarise", tier: "standard", steps: [] }] }).ok, false);
  // A number that cannot be read is a problem at its field, and nothing is sent.
  const typed = structuredClone(read1.draft);
  typed.routes[0].steps[0].max_output_tokens = "4k";
  typed.routes[0].steps[1].tile_min_text_height_px = "";
  const built = draft.ocrRouteConfigOf(typed);
  assert.deepEqual(built.problems.map((problem) => problem.place), [{ role: "transcribe", tier: "standard", tenant: null, step: 0, field: "max_output_tokens" }]);
  assert.equal("tile_min_text_height_px" in built.config.routes[0].steps[1], false, "an empty optional setting is left out");
  // The server's places put each problem next to its field; a role's own problem at the role; the rest in the list.
  const answered = draft.ocrRouteProblemsOf(
    ["transcribe/Standard/* step 1: image_long_edge must be 64-8192", "transcribe/High/user_1: an ensemble needs at least two non-shadow steps", "classify: missing the standard-tier default route", "version must be 1", "verify/Standard/* step 0: model key must look like provider/model"],
    [{ role: "transcribe", tier: "standard", tenant: null, step: 1, field: "image_long_edge" }, { role: "transcribe", tier: "high", tenant: "user_1", step: null, field: "mode" }, { role: "classify", tier: null, tenant: null, step: null, field: null }, { role: null, tier: null, tenant: null, step: null, field: "version" }, { role: "verify", tier: "standard", tenant: null, step: 0, field: "model" }],
  );
  const placed = draft.ocrRouteProblemsByPlace(read1.draft, answered);
  const [first, second] = read1.draft.routes;
  assert.deepEqual(placed.fields[draft.ocrRouteFieldKey(first.id, 1, "image_long_edge")], [answered[0].text]);
  assert.deepEqual(placed.fields[draft.ocrRouteFieldKey(second.id, null, "mode")], [answered[1].text]);
  assert.deepEqual(placed.roles.classify, [answered[2].text]);
  assert.deepEqual(placed.general, [answered[3].text, answered[4].text], "a route not in the draft is listed, never lost");
  // Adding a route takes a free tier and the role's standard steps; reordering moves one step.
  const added = draft.ocrNewRoute(read1.draft, "transcribe");
  assert.equal(added.tier, "fast");
  assert.deepEqual(added.steps.map((item) => item.image_long_edge), first.steps.map((item) => item.image_long_edge));
  assert.deepEqual(draft.ocrMoved(["a", "b", "c"], 2, -1), ["a", "c", "b"]);
  assert.deepEqual(draft.ocrMoved(["a", "b"], 0, -1), ["a", "b"]);
  // Every field the validator names is one the form shows.
  const named = new Set([...routing.matchAll(/problem\(\s*"(\w+)"/g), ...routing.matchAll(/at\(\s*(?:None|Some\(i\)),\s*"(\w+)"/g), ...routing.matchAll(/field: Some\("(\w+)"\)/g)].map((match) => match[1]));
  for (const field of named) assert.ok([...draft.OCR_STEP_FIELDS, ...draft.OCR_ROUTE_FIELDS, "version"].includes(field), field);
  assert.ok(named.has("image_long_edge") && named.has("tile_min_text_height_px") && named.has("mode"));
  assert.match(routing, /pub fn check\(config: RouteConfig\) -> Result<Self, Vec<RouteProblem>>/);
  assert.match(routing, /Self::check\(config\)\.map_err\(\|problems\| RouteError \{/, "one validator: from_config is check's texts");
  // The form: the model from the registered models through PremiumSelect, strategy and shadow as radio Segmented, typed Inputs.
  const form = read("src/components/ocr-admin/route-form.tsx");
  assert.doesNotMatch(form, /<select\b|<textarea\b|<input\b/);
  assert.match(form, /<PremiumSelect\s+id=\{`\$\{stepKey\}-model`\}\s+label="Model"[\s\S]{0,200}options=\{modelOptions\(step\.model\)\}/);
  assert.match(form, /\.\.\.models\.map\(\(model\) => \(\{ value: model\.key/);
  assert.match(form, /<Segmented<T>\s+semantics="radio"/);
  for (const choice of ["label=\"Strategy\"", "label=\"Runs\"", "label=\"Effort\"", "label=\"Thinking\"", "label=\"Quality tier\""]) assert.ok(form.includes(choice), choice);
  for (const value of ['{ value: "cascade"', '{ value: "ensemble"', '{ value: "shadow"']) assert.ok(form.includes(value), value);
  for (const field of ["max_output_tokens", "image_long_edge", "tile_min_text_height_px", "prompt_version"]) assert.match(form, new RegExp(`error=\\{problems\\("${field}"\\)\\}`), field);
  assert.match(form, /error=\{problems\("shadow"\)\}/);
  for (const action of ["Add a step", "Remove this route", "Move ${name} up", "Move ${name} down", "Remove ${name}"]) assert.ok(form.includes(action), action);
  // The view: one draft for both views, Check and Save as before, each problem placed.
  const view = read("src/components/ocr-admin/routes-view.tsx");
  assert.match(view, /options=\{VIEWS\} value=\{view\} onChange=\{switchView\}/);
  assert.match(view, /\{ value: "json", label: "Advanced \(JSON\)" \}/);
  assert.match(view, /setText\(ocrRoutesText\(ocrRouteConfigOf\(draft\)\.config\)\)/);
  assert.match(view, /const built = ocrRouteConfigOf\(draft\);\s*return built\.problems\.length \?/);
  assert.match(view, /setProblems\(ocrRouteProblemsOf\(outcome\.value\.problems, outcome\.value\.places\)\)|const found = ocrRouteProblemsOf\(outcome\.value\.problems, outcome\.value\.places\);/);
  assert.match(view, /<OcrRouteForm draft=\{draft\} onChange=\{changeDraft\} models=\{data\.models \?\? \[\]\} placed=\{placed\}/);
  assert.match(read("src/components/ocr-admin/admin-writes.ts"), /const places = Array\.isArray\(value\.places\) && value\.places\.length === problems\.length \? value\.places : \[\];/);
  // The server: places beside the problems on Check and on a refused Save; the registered models on the editor's read.
  const admin = read("services/wellfriend-core-rs/crates/wf-admin/src/ocr_operations.rs");
  assert.match(admin, /"valid": valid, "problems": problems, "places": places/);
  assert.match(admin, /&\[\("problems", problems\), \("places", places\)\]/);
  assert.match(admin, /RouteTable::check\(config\)\.map\(Some\)/);
  // QF-6400: the picker offers the AI model registry's tested models, which the workers register.
  assert.match(read(`${CRATE}/model_routes.rs`), /"models": crate::ai_models::engine_models\(&registry\),/);
  assert.match(read(`${CRATE}/ai_models.rs`), /\.filter\(\|m\| m\.tested\(\)\)\n\s+\.map\(\|m\| ocr_core::routing::EngineModel \{/);
  assert.match(read("src/lib/page-data/ocr-admin.ts"), /models\?: OcrEngineModel\[\];/);
  assert.match(read("services/wellfriend-ocr-rs/crates/ocr-models/src/presets.rs"), /fn the_production_engine_starts_without_a_model_and_the_mock_with_its_own\(/);
});

test("the Admin AI models page switches OCR between Off and the registry's tested models, and edits the registry (QF-6400)", async () => {
  const draft = await import(pathToFileURL(path.join(root, "src/components/ocr-admin/model-draft.ts")).href);
  // The form edits exactly the server's settings, prices in dollars per million tokens (stored as micro-USD).
  const server = read("services/wellfriend-core-rs/crates/wf-admin/src/ai_models.rs");
  const registry = read(`${CRATE}/ai_models.rs`);
  assert.deepEqual([...draft.OCR_THINKING_OFF], [...registry.matchAll(/^\s+"(disabled|between_tools|never)" => Some\(ThinkingOff::/gm)].map((match) => match[1]));
  for (const field of ["displayName", "enabled", "thinkingOff", "thinkingOffMaxEffort", "maxOutputTokens", "maxImageLongEdge", "contextTokens", "batchPercent", "priceTiers", "pageBudgetUsd"]) assert.ok(server.includes(`"${field}"`), field);
  const model = {
    id: "aimodel_x", key: "anthropic/new-model", provider: "anthropic", providerModel: "new-model", displayName: "New", enabled: true,
    thinkingOff: "between_tools", thinkingOffMaxEffort: "high", maxOutputTokens: 128000, maxImageLongEdge: 1568, contextTokens: 1000000,
    priceTiers: [{ upToPromptTokens: 100000, input: 100000, output: 500000, cacheRead: 10000, cacheWrite: 125000 }, { upToPromptTokens: null, input: 2000000, output: 10000000, cacheRead: 100000, cacheWrite: 2500000 }],
    batchPercent: 50, pageBudgetMicroUsd: 200000, probeStatus: "passed", probeDetail: null, probeRequestedAt: "", probedAt: null, selectable: true, updatedBy: "o", updatedAt: "t", active: false, pageCostUsd: 0.01, marginTimes: 3,
  };
  const round = draft.ocrModelBodyOf(draft.ocrModelDraftOf(model), false);
  assert.deepEqual(round.problems, []);
  assert.deepEqual(round.model.priceTiers, [{ upToPromptTokens: 100000, input: 0.1, output: 0.5, cacheRead: 0.01, cacheWrite: 0.125 }, { upToPromptTokens: null, input: 2, output: 10, cacheRead: 0.1, cacheWrite: 2.5 }]);
  assert.equal(round.model.thinkingOff, "between_tools");
  assert.equal(round.model.pageBudgetUsd, 0.2, "a model's own AI budget per page round-trips in dollars");
  assert.equal(draft.ocrModelBodyOf(draft.ocrNewModelDraft(), true).model.pageBudgetUsd, null, "empty: the worker's default");
  assert.ok(server.includes('model.get("pageBudgetUsd")'), "the server takes the budget in dollars");
  // A new model needs the provider's id and prices; a $0 price, a bad id or a bounded last band never goes out.
  const fresh = draft.ocrNewModelDraft();
  const empty = draft.ocrModelBodyOf(fresh, true);
  assert.deepEqual([...new Set(empty.problems.map((problem) => problem.field))], ["providerModel", "displayName", "bands.0.input", "bands.0.output", "bands.0.cacheRead", "bands.0.cacheWrite"]);
  const typed = { ...fresh, providerModel: "Bad Id", displayName: "X", bands: [{ upToPromptTokens: "5", input: "1", output: "0", cacheRead: "0.1", cacheWrite: "1.25" }] };
  assert.deepEqual(draft.ocrModelBodyOf(typed, true).problems.map((problem) => problem.field), ["providerModel", "bands.0.upToPromptTokens", "bands.0.output"]);
  assert.equal(draft.ocrProbeLabel({ probeStatus: "failed", probeDetail: "BadRequest (HTTP 400): no such model" }), "Test failed: BadRequest (HTTP 400): no such model");
  // The view: Off or a tested model through PremiumSelect; untested models stay visible but cannot be chosen.
  const view = read("src/components/ocr-admin/models-view.tsx");
  assert.doesNotMatch(view, /<select\b|<textarea\b|<input\b/);
  assert.match(view, /\{ value: OFF, label: "Off", description: "New OCR jobs are refused with a plain message; nothing is charged\." \}/);
  assert.match(view, /disabled: !model\.selectable,/);
  assert.match(view, /send\(\{ action: "switch", feature: "ocr", modelId: choice === OFF \? null : choice, expectedRevision: data\.switch\.revision, reason: trimmed \}\)/);
  assert.match(view, /<Segmented<OcrThinkingOff> semantics="radio"/);
  assert.match(view, /window\.setInterval\(\(\) => router\.refresh\(\), TEST_POLL_MS\)/, "the page follows a test call");
  for (const action of ["Test now", "Add and test", "Switch OCR off", "Switch OCR to this model"]) assert.ok(view.includes(action), action);
  assert.match(read("src/components/ocr-admin/admin-writes.ts"), /return post\("\/api\/admin\/ocr\/models", body\);/);
  // Served behind the owner gate as a page-data alias and an edge route.
  const alias = JSON.parse(read("services/wellfriend-core-rs/crates/wf-page-data/routes.json")).routes.find((route) => route.path === "/api/admin/page-data/admin/pages/ocr/models");
  assert.equal(alias?.gate, "admin-owner");
  assert.equal(alias?.target, "/internal/core-rs/admin/pages/ocr/models");
  assert.ok(JSON.parse(read("infra/core-rs/edge-rust-api-routes.json")).routes.some((route) => route.path === "/api/admin/ocr/models" && route.methods.includes("POST")));
});

test("a template's download layout is edited on the templates page and saved as its shaping", async () => {
  // docs/ocr/architecture.md §9.5: columns with display names and order, grain, date style, separators, currency, metadata.
  const shaping = await import(pathToFileURL(path.join(root, "src/lib/ocr/shaping.ts")).href);
  // The column keys are the API's (ocr_core::shaping::schema_field_keys): fields, line_items.<column>, q1… for questions.
  const schema = { properties: { invoice_number: { type: "string" }, total: { type: "number" }, line_items: { type: "array", items: { properties: { description: {}, amount: {} } } } } };
  assert.deepEqual(shaping.ocrShapingFieldKeys({ schema, queries: [] }), ["invoice_number", "total", "line_items.description", "line_items.amount"]);
  assert.deepEqual(shaping.ocrShapingFieldKeys({ schema: { fields: [{ name: "vendor" }, { name: "rows", items: [{ name: "qty" }] }] }, queries: [] }), ["vendor", "line_items.qty"]);
  assert.deepEqual(shaping.ocrShapingFieldKeys({ schema: null, queries: ["Who sent it?", "When?"] }), ["q1", "q2"]);
  assert.equal(shaping.ocrShapingFieldKeys({ schema: { type: "object" }, queries: [] }), null, "an unknown shape checks no column");
  // The client says what Shaping::parse and check_shaping would refuse.
  const keys = shaping.ocrShapingFieldKeys({ schema, queries: [] });
  const base = shaping.ocrShapingOf(null);
  assert.deepEqual(base, shaping.OCR_DEFAULT_SHAPING);
  assert.equal(shaping.ocrShapingProblem({ ...base, columns: [{ key: "$document", name: "No." }, { key: "total", name: "Total" }, { key: "line_items.amount" }] }, keys), null);
  assert.match(shaping.ocrShapingProblem({ ...base, columns: [{ key: "vendor" }] }, keys), /vendor is not a field of this template/);
  assert.equal(shaping.ocrShapingProblem({ ...base, columns: [{ key: "total", name: "Amount" }, { key: "line_items.amount" }] }, keys), null, "headers compare exactly");
  assert.match(shaping.ocrShapingProblem({ ...base, columns: [{ key: "total", name: "amount" }, { key: "line_items.amount" }] }, keys), /Two columns are named “amount”/);
  assert.match(shaping.ocrShapingProblem({ ...base, thousands: "." }, keys), /must differ from the decimal separator/);
  assert.match(shaping.ocrShapingProblem({ ...base, columns: [{ key: "total", name: "x".repeat(81) }] }, keys), /under 80 characters/);
  assert.deepEqual(shaping.ocrShapingForSave({ ...base, columns: [{ key: "total", name: "  " }, { key: "$pages", name: " Pages read " }] }).columns, [{ key: "total" }, { key: "$pages", name: "Pages read" }]);
  // Every option the API names exists in the editor, with the API's own values.
  const core = read("services/wellfriend-ocr-rs/crates/ocr-core/src/shaping.rs");
  for (const option of ["columns", "grain", "date_style", "decimal", "thousands", "currency", "metadata"]) assert.ok(core.includes(`"${option}"`), option);
  const editor = read("src/components/dashboard/ocr/ocr-template-shaping.tsx");
  for (const value of ['"document"', '"line_item"', '"iso"', '"dd/mm/yyyy"', '"mm/dd/yyyy"', '"none"', '"symbol"', '"code"', 'value: " "', "value: \"'\""]) assert.ok(editor.includes(value), value);
  // Shared primitives only: the dropdown is PremiumSelect, every choice a radio Segmented, metadata a Checkbox.
  assert.doesNotMatch(editor, /<select\b|<textarea\b|<input\b/);
  assert.match(editor, /<PremiumSelect[\s\S]{0,200}label="Add a column"/);
  assert.match(editor, /<Segmented<T>\s+semantics="radio"/);
  assert.match(editor, /<Checkbox checked=\{shaping\.metadata\}/);
  // Saved through the existing PATCH /templates/{id} `shaping`; null removes it.
  assert.match(editor, /control\.update\(template\.id, \{ shaping: next \? ocrShapingForSave\(next\) : null \}\)/);
  assert.match(read("src/lib/ocr/api.ts"), /export type OcrTemplateUpdate = \{ name\?: string; queries\?: string\[\]; schema\?: Record<string, unknown>; shaping\?: OcrShaping \| null \};/);
  assert.match(read(`${CRATE}/templates.rs`), /"name" \| "schema" \| "queries" \| "shaping"/, "the API takes shaping on PATCH");
  const view = read("src/components/dashboard/ocr/ocr-templates-view.tsx");
  assert.match(view, /mode === "layout" \? \(\s*<OcrTemplateShaping template=\{template\} control=\{control\} onDone=\{\(\) => setMode\("view"\)\} \/>/);
  assert.match(view, /mode === "view" && template\.status === "ready" \? <Button[\s\S]{0,200}onClick=\{\(\) => setMode\("layout"\)\}>Download layout<\/Button>/);
});

test("the AI-processing agreement is the owner's wording from one source, and while it is the placeholder there is no gate and no agreement shown (§14.4)", async () => {
  // One source: wf_ocr::consent's three constants, each the owner-wording placeholder until the owner replaces them.
  const consentRs = read(`${CRATE}/consent.rs`);
  const constant = (name) => consentRs.match(new RegExp(`pub const ${name}: &str = ([^;]+);`))?.[1].trim();
  assert.equal(constant("OWNER_WORDING_MARKER"), '"[OWNER WORDING NEEDED]"');
  for (const name of ["AGREEMENT_VERSION", "AGREEMENT_TEXT", "ACCEPT_LABEL"]) {
    assert.equal(constant(name), "OWNER_WORDING_MARKER", `OWNER: write ${name} in ${CRATE}/consent.rs (all three together)`);
  }
  // The placeholder is no agreement, so the gate is off: an agreement is in force only without the marker.
  assert.match(consentRs, /part\.trim\(\)\.is_empty\(\) \|\| part\.contains\(OWNER_WORDING_MARKER\)/);
  assert.match(read(`${CRATE}/config.rs`), /agreement: Agreement::owner\(\)\.map\(Arc::new\),/);
  assert.match(consentRs, /let Some\(agreement\) = config\.agreement\.as_deref\(\) else \{\s*return Ok\(\(\)\);\s*\};/);
  // The gate: browser job admission only (POST /jobs and /detect); API keys are never gated.
  const jobs = read(`${CRATE}/jobs.rs`);
  assert.match(jobs, /if channel == Channel::Browser \{\s*consent::require\(pool, config, &caller\.user_id\)\.await\?;\s*\}/);
  assert.equal(jobs.match(/consent::require\(/g)?.length, 1);
  // The account AI processing agreement gates every job that reaches the provider (QF-2591).
  assert.equal(jobs.match(/consent::require_ai_processing\(pool, &caller\.user_id\)/g)?.length, 1);
  assert.match(read(`${CRATE}/error.rs`), /ApiCode::ConsentRequired => "consent_required",/);
  // Erasure keeps acceptances as evidence under the pseudonym.
  assert.match(read(`${CRATE}/erasure.rs`), /UPDATE "OcrConsent" SET "userId" = \$2 WHERE "userId" = \$1/);

  // The browser writes none of the wording, and refuses placeholder text even if it were served.
  const consent = await import(pathToFileURL(path.join(root, "src/lib/ocr/consent.ts")).href);
  const { OCR_OWNER_WORDING_MARKER } = await import(pathToFileURL(path.join(root, "src/lib/ocr/deletion.ts")).href);
  const served = { object: "ocr.consent", active: true, agreement_version: "v1", text: "Approved text.\n\nSecond paragraph.", accept_label: "Approved line.", text_sha256: "a".repeat(64), accepted: false, accepted_at: null };
  const off = { object: "ocr.consent", active: false, agreement_version: null, text: null, accept_label: null, text_sha256: null, accepted: false, accepted_at: null };
  assert.equal(consent.ocrConsentNeeded(off), null, "no agreement in force: nothing shown");
  assert.equal(consent.ocrConsentNeeded({ ...served, accepted: true }), null, "accepted: nothing shown");
  for (const field of ["agreement_version", "text", "accept_label"]) {
    assert.equal(consent.ocrConsentNeeded({ ...served, [field]: OCR_OWNER_WORDING_MARKER }), null, `placeholder ${field} is never shown`);
  }
  assert.equal(consent.ocrConsentNeeded(served)?.text, served.text);
  assert.deepEqual(consent.ocrConsentParagraphs(served.text), ["Approved text.", "Second paragraph."]);

  // The upload page reads GET /consent and shows the agreement, through the shared ConsentField, instead of the form
  // only while one is needed; a job refused with consent_required reads it again.
  const view = read("src/components/dashboard/ocr/ocr-upload-view.tsx");
  assert.match(view, /Promise\.all\(\[getOcrUsage\(\{ signal \}\), getOcrConsent\(\{ signal \}\)\]\)/);
  assert.match(view, /const agreement = ocrConsentNeeded\(consent\);/);
  assert.match(view, /\{agreement \? \(\s*<OcrConsentPanel agreement=\{agreement\}[^>]*\/>\s*\) : \(\s*<OcrUploadForm /);
  assert.match(view, /upload\.failure\?\.code === "consent_required"/);
  const panel = withoutComments(read("src/components/dashboard/ocr/ocr-consent-panel.tsx"));
  assert.match(panel, /<ConsentField id="ocr-consent"[^>]*required[^>]*>\s*\{agreement\.accept_label\}\s*<\/ConsentField>/);
  assert.match(panel, /ocrConsentParagraphs\(agreement\.text\)/);
  assert.match(panel, /acceptOcrConsent\(\{ agreement_version: agreement\.agreement_version, text_sha256: agreement\.text_sha256 \}, intent\.current\)/);
  assert.doesNotMatch(panel, /<input|<Checkbox|<select/, "the agreement row is the shared ConsentField");
  assert.doesNotMatch(panel, /\b(I agree|I accept|I consent|third-party|train)/i, "no agreement wording outside the owner's source");
  assert.match(read("src/lib/ocr/errors.ts"), /case "consent_required":/);
  assert.match(read("src/lib/ocr/api.ts"), /ocrRequest<OcrConsent>\("POST", "\/api\/ocr\/v1\/consent", \{ json: input, idempotencyKey \}\)/);
});

// QF-9312: the public contract files follow the crate. Every path and method of `ROUTES` is in the OpenAPI file and
// in the caller matrix (docs/ocr/api-auth-matrix.md), so a route added in Rust without its contract fails here.
test("the OCR OpenAPI file and the auth matrix cover every route of the crate", () => {
  const openapi = JSON.parse(read("sdk/contracts/ocr-v1.openapi.json"));
  const matrix = read("docs/ocr/api-auth-matrix.md");
  const documented = new Map(Object.entries(openapi.paths).map(([route, item]) => [shape(route), Object.keys(item).map((method) => method.toUpperCase())]));
  const routes = crateRoutes();
  // The session-only plan, top-up and price-table routes are withdrawn while OCR is billed in credits (QF-3244: no
  // customer surface offers an OCR plan or top-up), so the public OpenAPI file leaves them out; the caller matrix keeps
  // a row for each.
  const withdrawn = new Set(["/api/ocr/v1/billing/tiers", "/api/ocr/v1/billing/top-ups", "/api/ocr/v1/billing/plan"]);
  const offered = new Map([...routes].filter(([route]) => !withdrawn.has(route)));
  assert.deepEqual([...documented.keys()].sort(), [...offered.keys()].sort(), "OpenAPI paths equal ROUTES except the withdrawn billing offers");
  for (const [route, methods] of routes) {
    if (!withdrawn.has(route)) assert.deepEqual([...documented.get(route)].sort(), [...methods].sort(), `OpenAPI methods of ${route}`);
    for (const method of methods) {
      const row = matrix.split("\n").find((line) => line.startsWith("|") && line.includes(`\`${method}\``) && shape(line).includes(`\`${route}\``));
      assert.ok(row, `${method} ${route} has a row in docs/ocr/api-auth-matrix.md`);
    }
  }
  for (const item of Object.values(openapi.paths)) {
    for (const [method, operation] of Object.entries(item)) {
      if (method !== "get") assert.ok(operation.security, "every operation names who may call it");
    }
  }
});

// QF-9311: a fresh OCR worker install names the OpenRouter key file when it is on the host, so OpenRouter models
// in the Admin registry are runnable without editing the environment by hand.
test("the OCR worker installer wires the OpenRouter key file when present", () => {
  const installer = read("scripts/install-ocr-worker.sh");
  assert.match(installer, /WELLFRIEND_OCR_OPENROUTER_API_KEY_FILE=\$config_root\/openrouter-key/);
  assert.match(installer, /\[\[ -e "\$config_root\/openrouter-key" \]\]/);
});
