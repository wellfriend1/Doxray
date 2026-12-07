// Stages the PDF editor's WebAssembly engine into public/editor-engine (QF-2802).
//
// The wasm-bindgen glue and the WebAssembly build are git-ignored and are not
// part of the web release archive, so the editor shipped without them and
// every editor session failed with "The PDF engine could not start". The
// pinned build (shared/editor-engine-pin.json) is kept outside the repository
// on the build host and on production; this script copies it in after
// verifying every file's SHA-256, and fails when no verified copy exists so a
// release can never ship without the engine.
//
//   node scripts/stage-editor-engine.mjs [--source DIR] [--target DIR] [--pin FILE]
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, renameSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const option = (name) => {
  const index = args.indexOf(name);
  return index >= 0 ? args[index + 1] : undefined;
};
const pin = JSON.parse(readFileSync(option("--pin") ?? path.join(root, "shared", "editor-engine-pin.json"), "utf8"));
const target = option("--target") ?? path.join(root, "public", "editor-engine");
const files = Object.entries(pin.files ?? {});
if (!/^0\.1\.0-[a-f0-9]{12}$/.test(pin.sdkVersion ?? "") || files.length !== 2) {
  console.error("EDITOR_ENGINE_PIN_INVALID");
  process.exit(1);
}
const sha256 = (file) => createHash("sha256").update(readFileSync(file)).digest("hex");
const verified = (directory) =>
  Boolean(directory) && files.every(([name, digest]) => existsSync(path.join(directory, name)) && sha256(path.join(directory, name)) === digest);

if (verified(target)) {
  console.log(`EDITOR_ENGINE_STAGED version=${pin.sdkVersion} source=already-present`);
  process.exit(0);
}
const candidates = [
  option("--source"),
  process.env.WELLFRIEND_EDITOR_ENGINE_DIR,
  `/opt/wellfriend-tools/editor-engine/${pin.sdkVersion}`,
  `/srv/editor-engine/${pin.sdkVersion}`,
].filter(Boolean);
const source = candidates.find(verified);
if (!source) {
  console.error(`EDITOR_ENGINE_MISSING version=${pin.sdkVersion}: no verified copy in ${candidates.join(", ")}`);
  process.exit(1);
}
mkdirSync(target, { recursive: true });
for (const [name] of files) {
  const temporary = path.join(target, `.${name}.${process.pid}`);
  copyFileSync(path.join(source, name), temporary);
  renameSync(temporary, path.join(target, name));
}
if (!verified(target)) {
  console.error("EDITOR_ENGINE_COPY_MISMATCH");
  process.exit(1);
}
console.log(`EDITOR_ENGINE_STAGED version=${pin.sdkVersion} source=${source}`);
