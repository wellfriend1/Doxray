// Runs the package tests.
//   - scripts/pdf-studio-interaction-tests.ts is the monorepo's own test file, mirrored unchanged. It is bundled with the
//     package aliases into .test-build/ (one level below the package root, so its `../src/...` reads land on the mirror).
//   - test/*.test.mjs are the package's own checks (mirror, import boundary, shims, engine pin, bundle).
// Usage: node scripts/test.mjs   (set WELLFRIEND_CHECKOUT=/path/to/wellfriend to also check the mirror is byte-equal to it)
import { build } from "esbuild";
import { mkdirSync, readdirSync, rmSync } from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { aliasPlugin, root } from "./aliases.mjs";

const MIRRORED_TESTS = ["scripts/pdf-studio-interaction-tests.ts"];
const out = path.join(root, ".test-build");
rmSync(out, { recursive: true, force: true });
mkdirSync(out, { recursive: true });
const files = [];
for (const test of MIRRORED_TESTS) {
  const outfile = path.join(out, path.basename(test).replace(/\.ts$/, ".mjs"));
  await build({
    entryPoints: [path.join(root, test)],
    outfile,
    bundle: true,
    format: "esm",
    platform: "node",
    target: "node22",
    jsx: "automatic",
    plugins: [aliasPlugin()],
    logLevel: "warning",
  });
  files.push(outfile);
}
const own = path.join(root, "test");
for (const name of readdirSync(own).filter((n) => n.endsWith(".test.mjs")).sort()) files.push(path.join(own, name));
const run = spawnSync(process.execPath, ["--test", ...files], { stdio: "inherit", cwd: root });
process.exit(run.status ?? 1);
