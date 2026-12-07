// Refreshes the mirror in src/ and shared/ from a wellfriend monorepo checkout, using mirror-manifest.txt.
//   node scripts/sync-from-wellfriend.mjs <wellfriend checkout>
import { readFileSync, copyFileSync, mkdirSync, existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const from = process.argv[2];
if (!from || !existsSync(path.join(from, "src"))) { console.error("usage: node scripts/sync-from-wellfriend.mjs <wellfriend checkout>"); process.exit(1); }
let changed = 0, missing = 0;
for (const entry of readFileSync(path.join(root, "mirror-manifest.txt"), "utf8").split("\n").filter(Boolean)) {
  const rel = entry.startsWith("../") ? entry.slice(3) : path.join("src", entry);
  const source = path.join(from, rel), target = path.join(root, rel);
  if (!existsSync(source)) { console.error("missing in source:", rel); missing++; continue; }
  const before = existsSync(target) ? readFileSync(target) : null;
  const after = readFileSync(source);
  if (!before || !before.equals(after)) { mkdirSync(path.dirname(target), { recursive: true }); copyFileSync(source, target); console.log("updated", rel); changed++; }
}
for (const pin of ["editor-engine-pin.json", "wellfriendpdf-sdk-pin.json"]) {
  const source = path.join(from, "shared", pin), target = path.join(root, "shared", pin);
  if (existsSync(source) && !readFileSync(source).equals(readFileSync(target))) { copyFileSync(source, target); console.log("updated shared/" + pin); changed++; }
}
console.log(`${changed} file(s) updated, ${missing} missing`);
process.exit(missing ? 1 : 0);
