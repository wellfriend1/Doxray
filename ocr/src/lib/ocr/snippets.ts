/**
 * Quick-start code for the OCR API keys page (architecture §14.1 item 8).
 * Kept outside the page components: the examples call `fetch` in the
 * reader's own code, never in Wellfriend's.
 */
export type OcrSnippetLanguage = "curl" | "python" | "node";

/**
 * Quick-start code for an OCR API key (architecture §14.1 item 8): upload a
 * file as a job, follow it, and fetch the JSON result. The key is read from
 * the `WELLFRIEND_OCR_KEY` environment variable, never pasted into code, and
 * every write sends an Idempotency-Key (the API requires one). The examples
 * name only Wellfriend OCR.
 */
export function ocrKeySnippet(language: OcrSnippetLanguage, origin: string): string {
  const base = `${origin.replace(/\/+$/, "")}/api/ocr/v1`;
  if (language === "curl") {
    return [
      "# Start a job: the file and its options (Read, plain text and JSON).",
      `curl -s -X POST "${base}/jobs" \\`,
      '  -H "Authorization: Bearer $WELLFRIEND_OCR_KEY" \\',
      '  -H "Idempotency-Key: $(uuidgen)" \\',
      "  -F file=@scan.pdf \\",
      `  -F 'options={"mode":"read","outputs":["txt","json"]}'`,
      "",
      "# Follow it until its status is completed (or partially_completed).",
      `curl -s "${base}/jobs/JOB_ID" -H "Authorization: Bearer $WELLFRIEND_OCR_KEY"`,
      "",
      "# Fetch the result.",
      `curl -s "${base}/jobs/JOB_ID/result?format=txt" -H "Authorization: Bearer $WELLFRIEND_OCR_KEY"`,
    ].join("\n");
  }
  if (language === "python") {
    return [
      "import json, os, time, uuid",
      "import requests",
      "",
      `BASE = "${base}"`,
      'HEADERS = {"Authorization": f"Bearer {os.environ[\'WELLFRIEND_OCR_KEY\']}"}',
      "",
      'with open("scan.pdf", "rb") as file:',
      "    job = requests.post(",
      '        f"{BASE}/jobs",',
      '        headers={**HEADERS, "Idempotency-Key": str(uuid.uuid4())},',
      '        files={"file": file},',
      '        data={"options": json.dumps({"mode": "read", "outputs": ["txt", "json"]})},',
      "    ).json()",
      "",
      'while job["status"] in ("queued", "running"):',
      "    time.sleep(2)",
      '    job = requests.get(f"{BASE}/jobs/{job[\'id\']}", headers=HEADERS).json()',
      "",
      'result = requests.get(f"{BASE}/jobs/{job[\'id\']}/result", params={"format": "json"}, headers=HEADERS).json()',
      'print(job["status"], len(result["pages"]), "pages")',
    ].join("\n");
  }
  return [
    'import { readFile } from "node:fs/promises";',
    'import { randomUUID } from "node:crypto";',
    "",
    `const base = "${base}";`,
    "const headers = { Authorization: `Bearer ${process.env.WELLFRIEND_OCR_KEY}` };",
    "",
    "const form = new FormData();",
    'form.set("file", new Blob([await readFile("scan.pdf")]), "scan.pdf");',
    'form.set("options", JSON.stringify({ mode: "read", outputs: ["txt", "json"] }));',
    "let job = await (await fetch(`${base}/jobs`, {",
    '  method: "POST",',
    '  headers: { ...headers, "Idempotency-Key": randomUUID() },',
    "  body: form,",
    "})).json();",
    "",
    'while (job.status === "queued" || job.status === "running") {',
    "  await new Promise((resolve) => setTimeout(resolve, 2000));",
    "  job = await (await fetch(`${base}/jobs/${job.id}`, { headers })).json();",
    "}",
    "",
    "const result = await (await fetch(`${base}/jobs/${job.id}/result?format=json`, { headers })).json();",
    "console.log(job.status, result.pages.length, \"pages\");",
  ].join("\n");
}

