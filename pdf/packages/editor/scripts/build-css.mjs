// Builds dist/styles.css: Tailwind (utilities used by the package sources) + the Wellfriend design tokens and control sheets.
// Usage: node scripts/build-css.mjs   (needs `tailwindcss`, `@tailwindcss/node`, `@tailwindcss/oxide` v4)
import { compile } from "@tailwindcss/node";
import { Scanner } from "@tailwindcss/oxide";
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const input = path.join(root, "src", "styles", "package.css");
const compiler = await compile(readFileSync(input, "utf8"), { base: path.dirname(input), onDependency: () => {} });
const scanner = new Scanner({ sources: [{ base: path.join(root, "src"), pattern: "**/*", negated: false }] });
const css = compiler.build(scanner.scan());
mkdirSync(path.join(root, "dist"), { recursive: true });
writeFileSync(path.join(root, "dist", "styles.css"), css);
console.log(`dist/styles.css ${css.length} bytes`);
