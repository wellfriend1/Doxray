// The package's own checks: the mirror is complete, every import resolves inside the package or to a declared
// dependency, no website module (next/*, the app transport, page-data) is reached except through a shim, and the
// engine pins agree. Run by scripts/test.mjs.
import assert from "node:assert/strict";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { resolveAlias, root, shims } from "../scripts/aliases.mjs";

const rel = (...p) => path.join(root, ...p);
const read = (...p) => readFileSync(rel(...p), "utf8");
const pkg = JSON.parse(read("package.json"));
const manifest = read("mirror-manifest.txt").split("\n").filter(Boolean);
const mirrorPath = (entry) => (entry.startsWith("../") ? entry.slice(3) : path.join("src", entry));
const HAND_WRITTEN = new Set(["index.ts", "env.d.ts", "styles/package.css"]);

const walk = (dir) =>
  readdirSync(dir).flatMap((name) => {
    const full = path.join(dir, name);
    return statSync(full).isDirectory() ? walk(full) : [full];
  });
const srcFiles = walk(rel("src")).map((f) => path.relative(rel("src"), f).split(path.sep).join("/"));
const codeFiles = srcFiles.filter((f) => /\.(ts|tsx)$/.test(f) && !f.endsWith(".d.ts"));
const importsOf = (source) =>
  [...source.matchAll(/(?:^|[\s;])(?:import|export)\s[^"';]*?from\s+"([^"]+)"|import\(\s*"([^"]+)"\s*\)|^import\s+"([^"]+)"/gm)].map(
    (m) => m[1] ?? m[2] ?? m[3],
  );

test("every mirrored file is present and every file under src/ is mirrored or hand-written", () => {
  for (const entry of manifest) assert.ok(existsSync(rel(mirrorPath(entry))), `${entry} is in the mirror`);
  const mirrored = new Set(manifest.filter((e) => !e.startsWith("../")));
  for (const file of srcFiles) {
    if (HAND_WRITTEN.has(file) || file.startsWith("shims/")) continue;
    assert.ok(mirrored.has(file), `src/${file} is listed in mirror-manifest.txt (or is a hand-written file)`);
  }
});

test("every import resolves inside the package, through a shim, or to a declared dependency", () => {
  const declared = new Set([...Object.keys(pkg.dependencies ?? {}), ...Object.keys(pkg.peerDependencies ?? {})]);
  const packageName = (s) => (s.startsWith("@") ? s.split("/").slice(0, 2).join("/") : s.split("/")[0]);
  for (const file of codeFiles) {
    for (const specifier of importsOf(read("src", file))) {
      if (specifier.startsWith(".")) {
        const base = path.resolve(path.dirname(rel("src", file)), specifier);
        assert.ok(["", ".ts", ".tsx", ".css", "/index.ts"].some((e) => existsSync(base + e)), `${file}: ${specifier} exists`);
      } else if (specifier.startsWith("@/") || specifier.startsWith("next/")) {
        assert.ok(resolveAlias(specifier), `${file}: ${specifier} resolves inside the package (mirror or shim)`);
      } else {
        assert.ok(declared.has(packageName(specifier)), `${file}: ${specifier} is a declared dependency`);
      }
    }
  }
});

test("only shims stand in for website modules: no next/* but the shimmed next/link, no app transport in Studio", () => {
  for (const file of codeFiles.filter((f) => !f.startsWith("shims/"))) {
    for (const specifier of importsOf(read("src", file))) {
      if (specifier.startsWith("next/")) assert.ok(shims.has(specifier), `${file}: ${specifier} is shimmed`);
    }
  }
  const studio = "components/document-editor/pdf-studio/";
  for (const file of codeFiles.filter((f) => f.startsWith(studio))) {
    const source = read("src", file);
    assert.ok(!/from "next\//.test(source), `${file} does not import next/*`);
    assert.ok(!source.includes("@/lib/browser-request"), `${file} does not import the app transport`);
  }
  assert.ok(!existsSync(rel("src", "components/document-editor/pdf-studio/host-next.tsx")), "host-next.tsx (the website's Next host) is not shipped");
  assert.ok(!/from "(@\/|next\/)/.test(read("src/components/document-editor/pdf-studio/host.tsx")), "host.tsx imports neither the app nor Next.js");
  assert.ok(read("src/shims/browser-request.ts").includes("studioRequest"), "the signing adapters' transport is the host's request");
});

test("tsconfig paths name the same shims as the bundler", () => {
  const paths = JSON.parse(read("tsconfig.json")).compilerOptions.paths;
  for (const [specifier, file] of shims) {
    assert.deepEqual(paths[specifier], ["./" + path.relative(root, file).split(path.sep).join("/")], `tsconfig paths for ${specifier}`);
  }
  for (const key of Object.keys(paths)) assert.ok(key === "@/*" || shims.has(key), `tsconfig path ${key} is a known shim`);
});

test("the engine pins agree with each other", () => {
  const engine = JSON.parse(read("shared/editor-engine-pin.json"));
  const sdk = JSON.parse(read("shared/wellfriendpdf-sdk-pin.json"));
  assert.equal(engine.sdkVersion, sdk.version);
  assert.equal(engine.sdkCommit, sdk.commit);
  assert.match(engine.sdkCommit, /^[0-9a-f]{40}$/);
  assert.equal(engine.sdkVersion, `0.1.0-${engine.sdkCommit.slice(0, 12)}`);
  for (const digest of Object.values(engine.files)) assert.match(digest, /^[0-9a-f]{64}$/);
});

test("the mirror is byte-equal to the monorepo checkout (WELLFRIEND_CHECKOUT)", { skip: !process.env.WELLFRIEND_CHECKOUT && "set WELLFRIEND_CHECKOUT" }, () => {
  const from = process.env.WELLFRIEND_CHECKOUT;
  const sourceOf = (entry) => path.join(from, entry.startsWith("../") ? entry.slice(3) : path.join("src", entry));
  for (const entry of manifest) {
    assert.ok(readFileSync(sourceOf(entry)).equals(readFileSync(rel(mirrorPath(entry)))), `${entry} equals the monorepo's`);
  }
  for (const pin of ["editor-engine-pin.json", "wellfriendpdf-sdk-pin.json"]) {
    assert.ok(readFileSync(path.join(from, "shared", pin)).equals(readFileSync(rel("shared", pin))), `shared/${pin} equals the monorepo's`);
  }
  assert.ok(readFileSync(path.join(from, "public/editor-engine/pdf-editor-worker.js")).equals(readFileSync(rel("worker/pdf-editor-worker.js"))), "the worker equals the monorepo's");
});

test("the built bundle reaches no website module and carries the pinned engine version", { skip: !existsSync(rel("dist/index.js")) && "run the build first" }, () => {
  const bundle = read("dist/index.js");
  assert.ok(!/from\s*["']next\//.test(bundle) && !/from\s*["']@\//.test(bundle), "no next/* or @/ import left in dist/index.js");
  assert.ok(bundle.includes(JSON.parse(read("shared/editor-engine-pin.json")).sdkVersion), "the engine version is the pinned one");
});
