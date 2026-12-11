const byId = (id) => document.getElementById(id);
const base = new URL("../", location.href);
const keyInput = byId("key");
let bearer = "";
let job = "";
let status;
let publication;
let records = [];
let timer;
let templates = new Map();
let savedTemplates = new Map();
let templateHistory = {};
let presetText = "";
let guidedBase;
let guidedDirty = false;
let fieldCount = 0;
let ocr;
let ocrDirty = false;
let ocrSelectCount = 0;

function populatePlan() {
  const selection = byId("template").value;
  guidedBase = savedTemplates.get(selection)?.plan ?? templates.get(selection);
  presetText = JSON.stringify(guidedBase, null, 2);
  byId("plan").value = presetText;
  const editor = byId("field-editor");
  editor.replaceChildren();
  guidedBase.fields.forEach(addPlanField);
  guidedDirty = false;
  byId("ocr-languages").replaceChildren();
  if (ocr.languages.some((language) => language.installed)) {
    (guidedBase.ocr_languages?.length ? guidedBase.ocr_languages : [ocr.default]).forEach(addOcrLanguage);
  }
  ocrDirty = false;
  updateOcrButton();
}

byId("template").addEventListener("change", populatePlan);

function updateOcrButton() {
  const count = byId("ocr-languages").children.length;
  byId("add-ocr-language").disabled = !count || count >= ocr.max_selected;
}

function addOcrLanguage(code) {
  const list = byId("ocr-languages");
  const primary = list.children.length === 0;
  const row = document.createElement("div");
  const select = document.createElement("select");
  select.id = `ocr-language-${++ocrSelectCount}`;
  select.required = true;
  select.setAttribute("aria-describedby", "ocr-help");
  const placeholder = new Option("Choose a language", "");
  placeholder.disabled = true;
  select.append(placeholder);
  for (const language of ocr.languages) {
    const option = new Option(
      `${language.name} (${language.code})${language.installed ? "" : " · not installed"}`,
      language.code,
    );
    option.disabled = !language.installed;
    select.append(option);
  }
  select.value = code ?? "";
  select.addEventListener("change", () => { ocrDirty = true; });
  const label = document.createElement("label");
  label.htmlFor = select.id;
  label.textContent = primary ? "Primary language" : "Additional language";
  row.append(label, select);
  if (!primary) {
    const remove = Object.assign(document.createElement("button"), {
      type: "button", className: "secondary", textContent: "Remove language",
    });
    remove.addEventListener("click", () => {
      row.remove();
      ocrDirty = true;
      updateOcrButton();
      byId("add-ocr-language").focus();
    });
    row.append(remove);
  }
  list.append(row);
  return select;
}

byId("add-ocr-language").addEventListener("click", () => {
  ocrDirty = true;
  addOcrLanguage().focus();
  updateOcrButton();
});

function selectedOcrLanguages() {
  const picks = Array.from(byId("ocr-languages").querySelectorAll("select"));
  const codes = picks.map((pick) => pick.value);
  const used = new Set();
  for (const [index, code] of codes.entries()) {
    const language = ocr.languages.find((entry) => entry.code === code);
    if (!language?.installed || used.has(code)) {
      picks[index].focus();
      throw new Error(used.has(code) ? "Choose each OCR language only once." : "Choose an installed OCR language.");
    }
    used.add(code);
  }
  return ocrDirty ? codes : undefined;
}

function addPlanField(field = {}) {
  const row = document.createElement("fieldset");
  const title = document.createElement("legend");
  title.textContent = "Extraction field";
  row.append(title);
  fieldCount += 1;
  for (const [key, labelText] of [["id", "Field ID"], ["label", "Label"], ["kind", "Value type"], ["description", "What to find"]]) {
    const control = document.createElement(key === "kind" ? "select" : "input");
    control.id = `plan-field-${fieldCount}-${key}`;
    control.name = `schema_${key}`;
    if (key === "kind") {
      control.append(...["text", "date", "money", "number"].map((kind) => new Option(kind[0].toUpperCase() + kind.slice(1), kind)));
    } else {
      control.maxLength = { id: 40, label: 80, description: 320 }[key];
      if (key === "id") {
        control.pattern = "[a-z0-9_]+";
        control.spellcheck = false;
      }
    }
    control.value = field[key] ?? (key === "kind" ? "text" : "");
    const label = document.createElement("label");
    label.htmlFor = control.id;
    label.textContent = labelText;
    row.append(label, control);
  }
  const remove = Object.assign(document.createElement("button"), {
    type: "button", className: "secondary", textContent: "Remove field",
  });
  remove.addEventListener("click", () => {
    row.remove();
    guidedDirty = true;
    byId("add-plan-field").focus();
  });
  row.append(remove);
  byId("field-editor").append(row);
  return row;
}

byId("field-editor").addEventListener("input", () => { guidedDirty = true; });
byId("add-plan-field").addEventListener("click", () => {
  if (byId("field-editor").children.length >= 16) return notice("Use at most sixteen fields.", true);
  guidedDirty = true;
  addPlanField().querySelector("input").focus();
});

function guidedPlan(data, formats) {
  const ids = data.getAll("schema_id");
  const labels = data.getAll("schema_label");
  const kinds = data.getAll("schema_kind");
  const descriptions = data.getAll("schema_description");
  if (!ids.length || new Set(ids).size !== ids.length || ids.some((id, index) => !id || !labels[index].trim())) {
    byId("guided").open = true;
    byId("guided").querySelector("input, button").focus();
    throw new Error("Give each extraction field a unique ID and a label.");
  }
  return {
    ...guidedBase, formats,
    fields: ids.map((id, index) => ({ id, label: labels[index], kind: kinds[index], description: descriptions[index] })),
    identity_field: ids.includes(guidedBase.identity_field) ? guidedBase.identity_field : null,
    match_fields: (guidedBase.match_fields ?? []).filter((id) => ids.includes(id)),
  };
}

function notice(text, error = false) {
  byId("notice").textContent = text;
  byId("notice").toggleAttribute("data-error", error);
}

async function request(path, options = {}) {
  const headers = new Headers(options.headers);
  headers.set("Authorization", `Bearer ${bearer}`);
  const response = await fetch(new URL(path, base), { ...options, headers });
  if (options.download && response.ok) return response.blob();
  const data = await response.json().catch(() => ({}));
  if (!response.ok) {
    const error = new Error(data.error?.message || data.error?.code || `HTTP ${response.status}`);
    error.status = response.status;
    throw error;
  }
  return data.result;
}

function post(path, value) {
  return request(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(value),
  });
}

function handle(form, action) {
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = event.submitter;
    if (button) button.disabled = true;
    try { await action(new FormData(form)); }
    catch (error) { notice(error.message, true); }
    finally { if (button) button.disabled = false; }
  });
}

handle(byId("connect"), async (data) => {
  openJob("");
  byId("workspace").hidden = true;
  bearer = data.get("token").trim();
  try {
    await request("v1/drafts");
    const catalog = await request("v1/extraction/templates");
    templates = new Map(catalog.templates.map(({ template, plan }) => [template, plan]));
    ocr = {
      ...catalog.ocr,
      languages: [...catalog.ocr.languages].sort((left, right) => left.name.localeCompare(right.name)),
    };
    byId("ocr-settings").hidden = !ocr.languages.some((language) => language.installed);
    await loadTemplateLibrary();
    populatePlan();
    byId("formats").replaceChildren();
    for (const format of catalog.formats) {
      const box = Object.assign(document.createElement("input"), {
        type: "checkbox", name: "format", value: format, id: `format-${format}`,
        checked: ["json", "csv", "zip"].includes(format),
      });
      const label = document.createElement("label");
      label.append(box, format === "document_zip" ? "Per-document ZIP" : format.toUpperCase());
      byId("formats").append(label);
    }
    byId("workspace").hidden = false;
    byId("connect").hidden = true;
    byId("connection").hidden = false;
    byId("token").value = "";
    keyInput.focus();
    notice("Connected to the workspace.");
  } catch (error) {
    bearer = "";
    byId("workspace").hidden = true;
    throw error;
  }
});

async function loadTemplateLibrary() {
  templateHistory = await request("v1/extraction/template-library");
  savedTemplates = new Map();
  const picker = byId("template");
  const selected = picker.value;
  for (const option of Array.from(picker.options).filter((option) => option.value.startsWith("saved:"))) option.remove();
  for (const [name, history] of Object.entries(templateHistory)) {
    const retiredAt = history.findLastIndex((item) => item.state === "retired");
    const approved = history.slice(retiredAt + 1).findLast((item) => item.state === "approved");
    if (!approved) continue;
    const value = `saved:${name}:${approved.version}`;
    savedTemplates.set(value, { name, ...approved });
    picker.append(new Option(`${name} · v${approved.version}`, value));
  }
  if (savedTemplates.has(selected) || templates.has(selected)) picker.value = selected;
}

for (const [buttonId, operation] of [["save-plan", "draft"], ["approve-plan", "approve"]]) {
  byId(buttonId).addEventListener("click", async () => {
    const button = byId(buttonId);
    button.disabled = true;
    try {
      const data = new FormData(byId("submit-job"));
      const name = data.get("template_name").trim();
      if (!name) {
        byId("template-name").focus();
        throw new Error("Enter a template name.");
      }
      const head = Object.hasOwn(templateHistory, name) ? templateHistory[name].at(-1) : undefined;
      const update = { operation, name, expected_head: head?.version ?? 0 };
      if (operation === "draft") {
        if (data.get("goal").trim()) throw new Error("Clear the extraction instruction before saving a field plan.");
        const formats = data.getAll("format");
        if (!formats.length) throw new Error("Select at least one export format.");
        const changed = data.get("plan").trim() !== presetText.trim();
        if (changed && guidedDirty) throw new Error("Edit either the guided fields or the plan JSON.");
        update.plan = guidedDirty
          ? guidedPlan(data, formats)
          : { ...JSON.parse(data.get("plan")), formats };
        const languages = selectedOcrLanguages();
        if (languages) update.plan.ocr_languages = languages;
      }
      const version = await post("v1/extraction/template-library", update);
      await loadTemplateLibrary();
      if (operation === "approve") {
        byId("template").value = `saved:${name}:${version.version}`;
        populatePlan();
      }
      notice(operation === "draft" ? `Saved ${name} draft v${version.version}.` : `Approved ${name} v${version.version}.`);
    } catch (error) {
      notice(error.message, true);
    } finally {
      button.disabled = false;
    }
  });
}

byId("disconnect").addEventListener("click", () => {
  bearer = "";
  records = [];
  openJob("");
  byId("workspace").hidden = true;
  byId("connection").hidden = true;
  byId("connect").hidden = false;
  byId("token").focus();
  notice("Disconnected.");
});

byId("preview-plan").addEventListener("click", async () => {
  const button = byId("preview-plan");
  button.disabled = true;
  try {
    const data = new FormData(byId("submit-job"));
    const instruction = data.get("goal").trim();
    if (!instruction) {
      byId("goal").focus();
      throw new Error("Enter extraction instructions to preview a plan.");
    }
    const formats = data.getAll("format");
    if (!formats.length) throw new Error("Select at least one export format.");
    const selection = data.get("template");
    if (!templates.has(selection) || guidedDirty || data.get("plan").trim() !== presetText.trim()) {
      throw new Error("Choose a built-in prefill before previewing instructions.");
    }
    const languages = selectedOcrLanguages();
    const key = `preview-${crypto.randomUUID()}`;
    const preview = await post(`v1/extraction/plans/${key}`, {
      kind: "goal", instruction, template: selection, formats,
      ocr_languages: languages,
    });
    if (byId("template").value !== selection || byId("goal").value.trim() !== instruction ||
        guidedDirty || byId("plan").value.trim() !== presetText.trim() ||
        JSON.stringify(selectedOcrLanguages()) !== JSON.stringify(languages)) {
      throw new Error("Setup changed while preparing the plan. Preview again.");
    }
    byId("goal").value = "";
    byId("plan").value = JSON.stringify(preview.plan, null, 2);
    byId("advanced").open = true;
    byId("plan").focus();
    notice("Review this plan before uploading and running it.");
  } catch (error) {
    notice(error.message, true);
  } finally {
    button.disabled = false;
  }
});

function path(suffix = "") {
  return `v1/jobs/${encodeURIComponent(job)}${suffix}`;
}

function openJob(key) {
  clearTimeout(timer);
  job = key;
  publication = undefined;
  byId("downloads").replaceChildren();
  byId("run-status").textContent = "No job open.";
  byId("progress").hidden = true;
  byId("job-actions").hidden = true;
  byId("review").hidden = true;
  byId("match-review").hidden = true;
  byId("fill-template").hidden = true;
  byId("fill-template").reset();
}

handle(byId("submit-job"), async (data) => {
  const formats = data.getAll("format");
  if (!formats.length) throw new Error("Select at least one export format.");
  const template = data.get("template");
  const saved = savedTemplates.get(template);
  const instruction = data.get("goal").trim();
  const custom = data.get("plan").trim() !== presetText.trim();
  if (instruction) throw new Error("Preview the instruction plan before uploading and running it.");
  if (custom && guidedDirty) throw new Error("Edit either the guided fields or the plan JSON for this run.");
  const languages = selectedOcrLanguages();
  let selection;
  if (custom) {
    const plan = JSON.parse(data.get("plan"));
    selection = { kind: "custom", plan: { ...plan, formats } };
  } else if (guidedDirty) {
    selection = { kind: "custom", plan: guidedPlan(data, formats) };
  } else if (saved) {
    selection = { kind: "saved", name: saved.name, version: saved.version, formats, ocr_languages: languages };
  } else {
    selection = { kind: "template", template, formats, ocr_languages: languages };
  }
  if (selection.kind === "custom" && languages) selection.plan.ocr_languages = languages;
  openJob(data.get("key"));
  const files = Array.from(byId("files").files);
  for (const [index, file] of files.entries()) {
    notice(`Uploading ${index + 1} of ${files.length}: ${file.name}`);
    const query = new URLSearchParams({ key: `${job}-upload-${index}`, name: file.name });
    const receipt = await request(`v1/drafts/attach?${query}`, { method: "POST", body: file });
    if (receipt.rejected) throw new Error(`${file.name}: ${receipt.rejected.detail}`);
  }
  await post(path(), { selection });
  notice("Job saved.");
  byId("run-title").focus();
  await refresh();
});

byId("open-job").addEventListener("click", async () => {
  if (!keyInput.reportValidity()) return;
  openJob(keyInput.value);
  try { await refresh(); }
  catch (error) { notice(error.message, true); }
});

async function refresh() {
  const currentJob = job;
  const next = await request(path());
  if (currentJob !== job) return;
  status = next;
  const active = ["queued", "analyzing", "extracting"].includes(status.stage);
  const label = {
    queued: "Queued", analyzing: "Reading documents", extracting: "Extracting fields",
    ready: "Exports are ready", canceled: "Canceled", failed: "Job paused after an error",
  }[status.stage] || status.stage;
  const progress = byId("progress");
  progress.hidden = !active;
  if (status.total) {
    progress.max = status.total;
    progress.value = status.completed;
  } else {
    progress.removeAttribute("value");
  }
  byId("run-status").textContent = status.failure
    ? `${label}: ${status.failure}`
    : `${label}${active && status.total ? ` · ${status.completed} of ${status.total}` : ""}`;
  byId("job-actions").hidden = false;
  byId("resume").hidden = !active;
  byId("cancel").hidden = !active;
  byId("retry").hidden = !["canceled", "failed"].includes(status.stage);
  clearTimeout(timer);
  if (active) timer = setTimeout(() => refresh().catch((error) => notice(error.message, true)), 1800);
  if (status.stage === "ready" && !publication) {
    notice("Extraction finished. Review the candidate values or download an export.");
    await loadExports();
  }
}

for (const [id, action] of [["resume", "work"], ["cancel", "cancel"], ["retry", "retry"]]) {
  byId(id).addEventListener("click", async (event) => {
    event.currentTarget.disabled = true;
    const button = event.currentTarget;
    try {
      await post(path(`/${action}`), { fence: status.fence });
      await refresh();
    } catch (error) { notice(error.message, true); }
    finally { button.disabled = false; }
  });
}

async function loadExports() {
  const currentJob = job;
  const next = await request(path("/review"));
  if (currentJob !== job) return;
  publication = next;
  const revision = publication.extraction_revision;
  const artifacts = path("/artifacts/");
  const artifactPath = (name) => `${artifacts}${encodeURIComponent(name)}?revision=${revision}`;
  byId("downloads").replaceChildren();
  for (const artifact of publication.artifacts) {
    const button = Object.assign(document.createElement("button"), {
      type: "button", className: "secondary", textContent: artifact.name === "documents.zip"
        ? "Download per-document ZIP" : `Download ${artifact.name.split(".").at(-1).toUpperCase()}`,
    });
    button.addEventListener("click", async () => {
      button.disabled = true;
      try {
        const blob = await request(artifactPath(artifact.name), { download: true });
        const url = URL.createObjectURL(blob);
        const link = Object.assign(document.createElement("a"), { href: url, download: artifact.name });
        link.click();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
      } catch (error) { notice(error.message, true); }
      finally { button.disabled = false; }
    });
    byId("downloads").append(button);
  }
  const content = await request(artifactPath("records.json"), { download: true });
  const report = JSON.parse(await content.text());
  if (currentJob !== job) return;
  records = report.sources.flatMap((source) => source.records.map((record, index) => ({
    source, record, index, fields: report.plan.fields,
  })));
  byId("record").replaceChildren(...records.map(({ source, index }, option) =>
    new Option(`#${source.occurrence} ${source.name} · candidate ${index + 1}`, option)));
  byId("review").hidden = !records.length;
  if (records.length) showRecord();
  else notice("No candidate values were extracted. Review the source findings in the JSON export.");
  showMatches(report);
  const workflow = report.workflow_result;
  const rows = workflow?.stages[workflow.output]?.rows ?? [];
  const targets = [
    ...records.map(({ source, index }, item) => new Option(`#${source.occurrence} ${source.name} · candidate ${index + 1}`, `record:${item}`)),
    ...rows.map((_, index) => new Option(`Workflow output · row ${index + 1}`, `workflow:${index}`)),
  ];
  byId("fill-target").replaceChildren(...targets);
  byId("fill-template").hidden = !targets.length;
}

handle(byId("fill-template"), async (data) => {
  const file = data.get("template_file");
  const type = file.name.split(".").at(-1).toLowerCase();
  if (!["pdf", "docx"].includes(type) || file.size > 16 * 1024 * 1024) {
    throw new Error("Choose a Word or PDF template up to 16 MiB.");
  }
  const [kind, index] = data.get("target").split(":");
  const query = new URLSearchParams({ revision: publication.extraction_revision });
  if (kind === "record") {
    const target = records[Number(index)];
    query.set("occurrence", target.source.occurrence);
    query.set("record", target.index);
  } else {
    query.set("workflow_row", index);
  }
  const blob = await request(path(`/fill-${type}?${query}`), { method: "POST", body: file, download: true });
  const url = URL.createObjectURL(blob);
  const link = Object.assign(document.createElement("a"), { href: url, download: `filled-record.${type}` });
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
  notice("Filled template is ready.");
});

let matchPairs = [];

function showMatches(report) {
  matchPairs = [...(report.match_suggestions ?? []), ...(report.link_decisions ?? [])];
  const label = ([occurrence, index]) => `#${occurrence} candidate ${index + 1}`;
  const pair = byId("match-pair");
  pair.replaceChildren(...matchPairs.map(({ left, right }, index) =>
    new Option(`${label(left)} / ${label(right)}`, index)));
  byId("match-review").hidden = !matchPairs.length;
  showMatchDetails();
}

function showMatchDetails() {
  const pair = matchPairs[byId("match-pair").value];
  const details = byId("match-details");
  details.replaceChildren();
  if (!pair) return;
  const labels = new Map(records[0].fields.map(({ id, label }) => [id, label]));
  const fieldNames = (fields = []) => fields.map((field) => labels.get(field) ?? field).join(", ") || "none";
  const summary = document.createElement("p");
  summary.textContent = pair.action
    ? `Saved decision: ${pair.action === "link" ? "Linked" : "Kept separate"}`
    : `Agree: ${fieldNames(pair.matching_fields)}. Similar: ${fieldNames(pair.similar_fields)}. Disagree: ${fieldNames(pair.conflicting_fields)}.`;
  details.append(summary);
  for (const [occurrence, index] of [pair.left, pair.right]) {
    const item = records.find((entry) => entry.source.occurrence === occurrence && entry.index === index);
    if (!item) continue;
    const line = document.createElement("p");
    line.textContent = `#${occurrence} ${item.source.name} · ${Object.entries(item.record.fields).map(([id, field]) =>
      `${labels.get(id)}: ${field.value}`).join(" · ")}`;
    details.append(line);
  }
  const action = byId("match-action");
  action.value = "";
  action.options.namedItem("clear-match").disabled = !pair.action;
}

byId("match-pair").addEventListener("change", showMatchDetails);
handle(byId("match-review"), async (data) => {
  const { left, right } = matchPairs[data.get("pair")];
  await post(path("/review"), {
    expected_revision: publication.extraction_revision,
    key: crypto.randomUUID(),
    reason: data.get("reason"),
    links: [{ left, right, action: data.get("action") }],
  });
  byId("match-reason").value = "";
  await loadExports();
  notice(`Match decision saved. Export revision ${publication.extraction_revision} is ready.`);
});

function showRecord() {
  const item = records[byId("record").value];
  byId("field").replaceChildren(...item.fields.map((field) => new Option(field.label, field.id)));
  showField();
}

function showField() {
  const record = records[byId("record").value].record;
  const field = byId("field").value;
  const candidate = record.fields[field];
  byId("candidate").textContent = candidate
    ? `${candidate.value} · ${describeEvidence(candidate.evidence)}${record.accepted?.includes(field) ? " · Accepted" : ""}`
    : "Unresolved. You can record a correction.";
  const decision = byId("decision");
  for (const option of decision.options) option.disabled = !candidate && option.value !== "correct";
  decision.value = candidate ? "accept" : "correct";
  showCorrection();
}

function describeEvidence(evidence) {
  if (evidence.kind === "reviewer") return "Reviewer correction";
  if (evidence.kind === "vision") return `Vision transcription · line ${evidence.line + 1}`;
  const locator = evidence.reference.locator;
  if (locator.page) return `PDF page ${locator.page}`;
  if (locator.address) return `Cell ${locator.address} · ${locator.part}`;
  if (locator.sheet && locator.row) return `${locator.sheet} · Row ${locator.row}, column ${locator.column}`;
  if (locator.row) return `Row ${locator.row}, column ${locator.column}`;
  if (locator.part === "slide" || locator.part === "slide-table") {
    return `Slide ${locator.ordinal} · segment ${locator.segment}${locator.hidden ? " · hidden" : ""}`;
  }
  if (locator.part === "word-text") return `Word text · line ${locator.ordinal}, segment ${locator.segment}`;
  if (locator.part) return `Document part ${locator.part}`;
  if (locator.line) return `Line ${locator.line}`;
  return "Native source evidence";
}

function showCorrection() {
  const correcting = byId("decision").value === "correct";
  byId("correction").hidden = !correcting;
  byId("value").required = correcting;
}

byId("record").addEventListener("change", showRecord);
byId("field").addEventListener("change", showField);
byId("decision").addEventListener("change", showCorrection);
handle(byId("review"), async (data) => {
  const item = records[data.get("record")];
  const action = data.get("decision");
  const decision = action === "correct" ? { action, value: data.get("value") } : { action };
  await post(path("/review"), {
    expected_revision: publication.extraction_revision,
    key: crypto.randomUUID(),
    reason: data.get("reason"),
    changes: [{ occurrence: item.source.occurrence, record: item.index, field: data.get("field"), decision }],
  });
  byId("reason").value = "";
  byId("value").value = "";
  await loadExports();
  notice(`Review saved. Export revision ${publication.extraction_revision} is ready.`);
});
