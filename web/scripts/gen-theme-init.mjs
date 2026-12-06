// Writes static/theme-init.js from Chaaya's head script, so the page can paint the stored theme
// before first paint without an inline <script> (the page's CSP allows no inline script but the
// hashed ones SvelteKit adds itself).
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { themeScript } from "@nrynss/chaaya/theme";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
mkdirSync(join(root, "static"), { recursive: true });
writeFileSync(join(root, "static", "theme-init.js"), `${themeScript}\n`);
