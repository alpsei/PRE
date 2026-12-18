// Module hooks for the frontend tests (Node strips TypeScript types itself):
// - extensionless relative imports ("./dom") resolve to the .ts file next to them;
// - `src/ipc.ts` (Tauri + import.meta.env) is replaced by `ipc-stub.ts`, so no backend, no host tool is touched.
import { existsSync } from "node:fs";
import { fileURLToPath, pathToFileURL } from "node:url";
import path from "node:path";

const stub = pathToFileURL(path.resolve(path.dirname(fileURLToPath(import.meta.url)), "ipc-stub.ts")).href;

export async function resolve(specifier, context, next) {
  if (/^\.\.?\//.test(specifier) && context.parentURL?.startsWith("file:")) {
    const base = path.resolve(path.dirname(fileURLToPath(context.parentURL)), specifier);
    if (path.basename(base) === "ipc" && path.basename(path.dirname(base)) === "src") return { url: stub, shortCircuit: true };
    if (!path.extname(base) && existsSync(`${base}.ts`)) return { url: pathToFileURL(`${base}.ts`).href, shortCircuit: true };
  }
  return next(specifier, context);
}
