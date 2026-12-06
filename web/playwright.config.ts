import { defineConfig } from "@playwright/test";

// The check drives the real binary: it needs `npm run build` here and
// `cargo build --example dashboard_demo` at the repository root first (see docs/dashboard.md).
export default defineConfig({
  testDir: "e2e",
  timeout: 30_000,
  fullyParallel: false,
  workers: 1,
  reporter: "list",
  use: { browserName: "chromium" }
});
