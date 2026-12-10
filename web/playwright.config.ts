import { defineConfig } from "@playwright/test";

// The check drives the real binary: it needs `npm run build` here and
// `cargo build --example dashboard_demo --example public_demo` at the repository root first (see
// docs/dashboard.md). e2e/public.spec.ts also needs `openssl` for its throwaway certificate.
export default defineConfig({
  testDir: "e2e",
  timeout: 30_000,
  fullyParallel: false,
  workers: 1,
  reporter: "list",
  // CI sets PW_CHROME_CHANNEL=chrome to drive the runner's preinstalled Google Chrome instead of
  // downloading Chromium; locally the default Playwright Chromium is used.
  use: {
    browserName: "chromium",
    ...(process.env.PW_CHROME_CHANNEL ? { channel: process.env.PW_CHROME_CHANNEL } : {})
  }
});
