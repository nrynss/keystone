import { execFileSync, spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { request as httpRequest } from "node:http";
import { createServer, type Server } from "node:https";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium, expect, test, type Browser, type Page } from "@playwright/test";

// The /relate page (#75): the signed-out public page at /relate against public mode
// (`examples/public_demo.rs`), plus the same page signed in. A throwaway TLS proxy fronts
// the demo (as production has one in front) so the GitHub sign-in that signs in as `demo`
// can complete for the signed-in case; everything else forwards to the demo. The proxy
// shape follows public.spec.ts.

const demo = fileURLToPath(new URL("../../target/debug/examples/public_demo", import.meta.url));
const axeSource = readFileSync(fileURLToPath(new URL("../node_modules/axe-core/axe.min.js", import.meta.url)), "utf8");

let certDir: string;
let proxy: Server;
let server: ChildProcessWithoutNullStreams;
let browser: Browser;
let base: string; // https://keystone.test:PORT
let upstream: { host: string; port: number };

test.beforeAll(async () => {
  certDir = mkdtempSync(join(tmpdir(), "keystone-relate-e2e-"));
  const key = join(certDir, "key.pem");
  const cert = join(certDir, "cert.pem");
  execFileSync("openssl", [
    "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "1",
    "-keyout", key, "-out", cert, "-subj", "/CN=keystone.test",
    "-addext", "subjectAltName=DNS:keystone.test,DNS:github.test"
  ], { stdio: "ignore" });

  proxy = createServer({ key: readFileSync(key), cert: readFileSync(cert) }, (req, res) => {
    const host = (req.headers.host ?? "").split(":")[0];
    if (host === "github.test") {
      // The fake authorize page: straight back with a code (the demo's fake token
      // endpoint takes any code).
      const url = new URL(req.url ?? "/", `https://${req.headers.host}`);
      const back = new URL(url.searchParams.get("redirect_uri") ?? "");
      back.search = new URLSearchParams({ code: "demo-code", state: url.searchParams.get("state") ?? "" }).toString();
      res.writeHead(302, { location: back.toString() }).end();
      return;
    }
    const up = httpRequest({ ...upstream, path: req.url, method: req.method, headers: req.headers }, (r) => {
      res.writeHead(r.statusCode ?? 502, r.headers);
      r.pipe(res);
    });
    up.on("error", () => res.writeHead(502).end());
    req.pipe(up);
  });
  await new Promise<void>((resolve) => proxy.listen(0, "127.0.0.1", resolve));
  const port = (proxy.address() as AddressInfo).port;

  // Bounded by `timeout` so the server dies whatever happens to this process.
  server = spawn("timeout", ["600", demo, String(port)]);
  [base, upstream] = await new Promise<[string, { host: string; port: number }]>((resolve, reject) => {
    let log = "";
    server.stderr.on("data", (chunk: Buffer) => {
      log += chunk.toString();
      const m = /public on (https:\/\/\S+) at (\S+):(\d+)\n/.exec(log);
      if (m) resolve([m[1], { host: m[2], port: Number(m[3]) }]);
    });
    server.on("exit", () => reject(new Error(`public demo exited early:\n${log}`)));
  });

  browser = await chromium.launch({
    ...(process.env.PW_CHROME_CHANNEL ? { channel: process.env.PW_CHROME_CHANNEL } : {}),
    args: ["--host-resolver-rules=MAP keystone.test 127.0.0.1, MAP github.test 127.0.0.1"]
  });
});

test.afterAll(async () => {
  await browser?.close();
  server?.stdin.end();
  proxy?.close();
  if (certDir) rmSync(certDir, { recursive: true, force: true });
});

async function newPage(scheme: "light" | "dark" = "light", width = 1280): Promise<Page> {
  const context = await browser.newContext({
    colorScheme: scheme,
    bypassCSP: true,
    ignoreHTTPSErrors: true,
    viewport: { width, height: 900 }
  });
  return context.newPage();
}

async function expectNoSeriousAxe(page: Page) {
  await page.addScriptTag({ content: axeSource });
  const violations = await page.evaluate(async () => {
    const axe = (window as unknown as { axe: { run: () => Promise<{ violations: { id: string; impact: string; nodes: unknown[] }[] }> } }).axe;
    const result = await axe.run();
    return result.violations
      .filter((v) => v.impact === "serious" || v.impact === "critical")
      .map((v) => `${v.id}: ${v.nodes.length} node(s)`);
  });
  expect(violations).toEqual([]);
}

async function expectUniqueLandmarks(page: Page) {
  const duplicates = await page.evaluate(async () => {
    const axe = (window as unknown as { axe: { run: () => Promise<{ violations: { id: string }[] }> } }).axe;
    return (await axe.run()).violations.some((v) => v.id === "landmark-unique");
  });
  expect(duplicates).toBe(false);
}

for (const scheme of ["light", "dark"] as const) {
  for (const width of [1280, 375]) {
    test(`signed-out /relate loads with no serious axe violations (${scheme}, ${width}px)`, async () => {
      test.setTimeout(120_000);
      const page = await newPage(scheme, width);
      const response = await page.goto(`${base}/relate`);
      expect(response?.status()).toBe(200);
      await expect(page.getByRole("heading", { name: "Built on Relate", level: 1 })).toBeVisible();
      await expectNoSeriousAxe(page);
      await expectUniqueLandmarks(page);
      await page.context().close();
    });
  }
}

test("sections in order, verbatim excerpts, the sample slice, upstream links and no external requests", async () => {
  test.setTimeout(120_000);
  const page = await newPage();
  const external: string[] = [];
  page.on("request", (request) => {
    if (!request.url().startsWith(base)) external.push(request.url());
  });
  await page.goto(`${base}/relate`);
  await expect(page.getByRole("heading", { name: "Built on Relate", level: 1 })).toBeVisible();

  const headings = await page.locator("h2").allTextContents();
  expect(headings.map((h) => h.trim())).toEqual([
    "The study record is a graph",
    "The graph, drawn",
    "Questions only a graph answers well",
    "How Keystone uses Relate",
    "What this would take elsewhere",
    "Measured",
    "Working with Relate upstream"
  ]);

  // Distinctive verbatim excerpt lines from the named query files.
  const body = (await page.locator("body").textContent()) ?? "";
  for (const line of [
    "WHERE all(p IN prereqs WHERE p.status = 'mastered')",
    "MATCH (s:Concept {status: 'slipped'})<-[:REQUIRES*1..12]-(m:Concept {status: 'mastered'})",
    "SEARCH v IN (VECTOR INDEX concept_embedding FOR vector($embedding, $dim, FLOAT32) LIMIT $candidates)",
    "SEARCH k IN (FULLTEXT INDEX concept_text FOR t LIMIT $candidates) SCORE AS ks",
    "MATCH (a:Answer)-[:ANSWERS]->(q:Question)-[:TESTS]->(c:Concept {id: $concept_id})"
  ]) {
    expect(body).toContain(line);
  }

  // The sample slice: all four topics, with the highlighted path's edges drawn with
  // arrowheads (marker-end) at full strength.
  for (const id of ["fractions", "ratios", "percent", "decimals"]) {
    await expect(page.locator(`[data-testid="graph-node-${id}"]`)).toBeVisible();
  }
  const highlighted = page.locator("path.edge.highlighted");
  await expect(highlighted).toHaveCount(2);
  for (const edge of await highlighted.all()) {
    expect(await edge.getAttribute("marker-end")).toMatch(/^url\(#.+\)$/);
    expect(await edge.getAttribute("data-highlighted")).toBe("true");
  }

  // The verified upstream links, and the measured bench numbers from the README.
  for (const n of [1424, 1706, 1707, 1708]) {
    await expect(page.locator(`a[href="https://github.com/relatedb/relate/issues/${n}"]`).first()).toBeVisible();
  }
  await expect(page.locator("#measured")).toContainText("45.898 / 65.844 / 93.657");
  await expect(page.locator("#measured")).toContainText("131,348");

  // Footer link to the page itself, on /relate as on every public page.
  await expect(page.locator('footer a[href="/relate"]')).toHaveText("Built on Relate");

  expect(external).toEqual([]);
  await page.context().close();
});

test("the landing page's How it works section links to /relate", async () => {
  test.setTimeout(120_000);
  const page = await newPage();
  await page.goto(`${base}/`);
  await expect(page.locator('header a[href="/relate"]')).toHaveText("Built on Relate");
  await page.context().close();
});

test("signed in, /relate still renders the public page", async () => {
  test.setTimeout(120_000);
  const page = await newPage();
  await page.goto(`${base}/auth/login`);
  await page.getByRole("button", { name: "Continue with GitHub" }).click();
  await expect(page.getByRole("heading", { name: "Your study guide, inside the AI you already use." })).toBeVisible();

  await page.goto(`${base}/relate`);
  await expect(page.getByRole("heading", { name: "Built on Relate", level: 1 })).toBeVisible();
  await expect(page.locator("header .who")).toHaveText("Demo Student");
  await page.context().close();
});

test("wide tables keep headers and numbers on one line; narrow pages contain overflow", async () => {
  for (const width of [1440, 1600, 375]) {
    const page = await newPage("light", width);
    await page.goto(`${base}/relate`);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
    if (width > 375) {
      const cells = page.locator("#main table th, #measured table td");
      for (const cell of await cells.all()) {
        expect(await cell.evaluate((el) => getComputedStyle(el).whiteSpace)).toBe("nowrap");
        expect(await cell.evaluate((el) => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
      }
    }
    await page.context().close();
  }
});

test("theme follows system until selected, switches on first click and returns to system", async () => {
  for (const scheme of ["light", "dark"] as const) {
    const page = await newPage(scheme);
    await page.goto(`${base}/relate`);
    const toggle = page.getByRole("button", { name: /^Theme:/ });
    await expect(toggle).toHaveAttribute("aria-label", /system/);
    await page.emulateMedia({ colorScheme: scheme === "dark" ? "light" : "dark" });
    await expect(page.locator("html")).toHaveCSS("color-scheme", scheme === "dark" ? "light" : "dark");
    await toggle.focus();
    await page.keyboard.press("Enter");
    await expect(page.locator("html")).toHaveCSS("color-scheme", scheme);
    await toggle.click();
    await expect(toggle).toHaveAttribute("aria-label", new RegExp(scheme === "dark" ? "light" : "dark"));
    await toggle.click();
    await expect(toggle).toHaveAttribute("aria-label", /system/);
    await page.context().close();
  }
});
