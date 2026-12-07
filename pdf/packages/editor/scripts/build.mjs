// Builds dist/index.js (ESM bundle with the peer/runtime dependencies left external). Styles: scripts/build-css.mjs.
// Usage: node scripts/build.mjs   (needs `esbuild`; the engine version comes from shared/editor-engine-pin.json)
import { build } from "esbuild";
import { readFileSync, mkdirSync, copyFileSync } from "node:fs";
import path from "node:path";
import { aliasPlugin, root } from "./aliases.mjs";

const pin = JSON.parse(readFileSync(path.join(root, "shared", "editor-engine-pin.json"), "utf8"));
const engineVersion = pin.sdkVersion ?? pin.version;
if (!engineVersion) throw new Error("shared/editor-engine-pin.json names no sdkVersion");

const EXTERNAL = /^(react|react-dom|react\/jsx-runtime|lucide-react|class-variance-authority|clsx|tailwind-merge|@radix-ui\/.+)$/;

mkdirSync(path.join(root, "dist"), { recursive: true });
await build({
  entryPoints: [path.join(root, "src", "index.ts")],
  outfile: path.join(root, "dist", "index.js"),
  bundle: true,
  format: "esm",
  platform: "browser",
  target: "es2022",
  jsx: "automatic",
  sourcemap: true,
  define: { "process.env.NEXT_PUBLIC_EDITOR_ENGINE_VERSION": JSON.stringify(engineVersion) },
  plugins: [aliasPlugin({ external: EXTERNAL })],
  logLevel: "info",
});
copyFileSync(path.join(root, "types", "index.d.ts"), path.join(root, "dist", "index.d.ts"));
console.log(`built @wellfriendpdf/editor (engine ${engineVersion})`);
