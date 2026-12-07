// The one alias map of the package. The mirrored sources import the website by `@/...` and a few website modules;
// the package resolves them here (the bundle, the demo and the tests share it; tsconfig.json "paths" mirrors it):
//   - `@/...`           -> src/... (the mirror keeps the website layout)
//   - the shims below   -> src/shims/... (what the host supplies instead of the website)
import { existsSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const src = (...p) => path.join(root, "src", ...p);

export const shims = new Map([
  ["next/link", src("shims", "next-link.tsx")],
  ["@/lib/browser-request", src("shims", "browser-request.ts")],
  ["@/lib/page-data/account", src("shims", "page-data-account.ts")],
  ["@/lib/page-data/billing", src("shims", "page-data-billing.ts")],
  ["@/lib/organisations/api-client", src("shims", "organisations-api-client.ts")],
]);

const isFile = (p) => existsSync(p) && statSync(p).isFile();

/** The file an `@/...` or shimmed import resolves to inside the package, or null. */
export function resolveAlias(specifier) {
  const hit = shims.get(specifier);
  if (hit) return hit;
  if (!specifier.startsWith("@/")) return null;
  const base = src(specifier.slice(2));
  for (const e of ["", ".ts", ".tsx", ".css", "/index.ts", "/index.tsx"]) if (isFile(base + e)) return base + e;
  return null;
}

/** esbuild plugin: resolves the aliases; `external` (a RegExp) leaves matching bare imports to the consumer's bundler. */
export function aliasPlugin({ external } = {}) {
  return {
    name: "wellfriend-aliases",
    setup(b) {
      b.onResolve({ filter: /^(@\/|next\/)/ }, (args) => {
        const file = resolveAlias(args.path);
        if (file) return { path: file };
        return { errors: [{ text: `Unresolved ${args.path} (not in the package mirror and not shimmed)` }] };
      });
      if (external) b.onResolve({ filter: external }, (args) => ({ path: args.path, external: true }));
    },
  };
}
