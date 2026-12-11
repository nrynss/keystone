// The media budget (docs/design/landing-page.md sections 3 and 12): everything under
// web/static/media/ is embedded in the Keystone binary, so the total must stay at or
// under 25 MB and any single clip at or under 3 MB. Runs as part of `npm run build`.
// Walks subdirectories too, so nested media cannot evade the budget.
import { readdirSync, statSync } from "node:fs";
import { join, extname, relative } from "node:path";

const dir = new URL("../static/media/", import.meta.url).pathname;
const MAX_TOTAL = 25 * 1024 * 1024;
const MAX_CLIP = 3 * 1024 * 1024;
const CLIP_EXTS = new Set([".mp4", ".webm", ".mov"]);

let total = 0;
const problems = [];

function walk(path) {
  for (const entry of readdirSync(path, { withFileTypes: true })) {
    const full = join(path, entry.name);
    if (entry.isDirectory()) {
      walk(full);
    } else if (entry.isFile()) {
      const { size } = statSync(full);
      total += size;
      if (CLIP_EXTS.has(extname(entry.name).toLowerCase()) && size > MAX_CLIP) {
        problems.push(
          `${relative(dir, full)}: ${(size / 1024 / 1024).toFixed(2)} MB clip over the 3 MB limit`
        );
      }
    }
  }
}

walk(dir);
if (total > MAX_TOTAL) {
  problems.push(`media total ${(total / 1024 / 1024).toFixed(2)} MB over the 25 MB limit`);
}
if (problems.length > 0) {
  console.error(`media budget exceeded:\n${problems.map((p) => `  ${p}`).join("\n")}`);
  process.exit(1);
}
console.log(`media budget ok: ${(total / 1024).toFixed(1)} KB total in static/media/`);
