// Builds the standalone demo into demo/dist (bundles React; the package source is used directly).
import { build } from "esbuild";
import { cpSync, mkdirSync, existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { aliasPlugin, root } from "../scripts/aliases.mjs";

const out = path.join(root, "demo", "dist");
const pin = JSON.parse(readFileSync(path.join(root, "shared", "editor-engine-pin.json"), "utf8"));
if (!existsSync(path.join(root, "dist", "styles.css"))) execFileSync(process.execPath, [path.join(root, "scripts", "build-css.mjs")], { stdio: "inherit" });
mkdirSync(out, { recursive: true });
await build({
  entryPoints: [path.join(root, "demo", "main.tsx")],
  outfile: path.join(out, "main.js"),
  bundle: true, format: "esm", platform: "browser", target: "es2022", jsx: "automatic", sourcemap: true,
  define: { "process.env.NEXT_PUBLIC_EDITOR_ENGINE_VERSION": JSON.stringify(pin.sdkVersion), "process.env.NODE_ENV": '"production"' },
  plugins: [aliasPlugin()],
  loader: { ".css": "empty" },
});
cpSync(path.join(root, "demo", "index.html"), path.join(out, "index.html"));
cpSync(path.join(root, "dist", "styles.css"), path.join(out, "styles.css"));
mkdirSync(path.join(out, "editor-engine"), { recursive: true });
cpSync(path.join(root, "worker", "pdf-editor-worker.js"), path.join(out, "editor-engine", "pdf-editor-worker.js"));
console.log("demo built in demo/dist; stage the engine with: npm run stage-engine");
