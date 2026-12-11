import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { chromium, expect, test, type Browser, type Page } from "@playwright/test";

// The public pages (#46): the signed-out landing page at /, /help and /privacy, against
// public mode (`examples/public_demo.rs`: host `keystone.test`, no browser signed in).
// The demo serves plain HTTP on a loopback port; Chromium resolves keystone.test to
// 127.0.0.1. No sign-in flow is needed here: signed-out is the state under test, and the
// signed-in dashboard is covered by dashboard.spec.ts and public.spec.ts.

const demo = fileURLToPath(new URL("../../target/debug/examples/public_demo", import.meta.url));
const axeSource = readFileSync(fileURLToPath(new URL("../node_modules/axe-core/axe.min.js", import.meta.url)), "utf8");

let server: ChildProcessWithoutNullStreams;
let browser: Browser;
let base: string; // http://keystone.test:upstreamPort

test.beforeAll(async () => {
  // Bounded by `timeout` so the server dies whatever happens to this process. The port
  // argument only names the (unused here) https base the demo prints.
  server = spawn("timeout", ["600", demo, "443"]);
  base = await new Promise<string>((resolve, reject) => {
    let log = "";
    server.stderr.on("data", (chunk: Buffer) => {
      log += chunk.toString();
      const m = /public on https:\/\/\S+ at (\S+):(\d+)\n/.exec(log);
      if (m) resolve(`http://${"keystone.test"}:${m[2]}`);
    });
    server.on("exit", () => reject(new Error(`public demo exited early:\n${log}`)));
  });
  browser = await chromium.launch({
    ...(process.env.PW_CHROME_CHANNEL ? { channel: process.env.PW_CHROME_CHANNEL } : {}),
    // The demo serves plain HTTP here, but production is behind TLS: treat the origin as
    // secure so the clipboard API (a secure-context API) is available to the copy test,
    // as it is for real visitors.
    args: [
      "--host-resolver-rules=MAP keystone.test 127.0.0.1",
      `--unsafely-treat-insecure-origin-as-secure=${base}`
    ]
  });
});

test.afterAll(async () => {
  await browser?.close();
  server?.stdin.end();
  server?.kill("SIGTERM");
});

async function themedPage(scheme: "light" | "dark", width: number): Promise<Page> {
  const context = await browser.newContext({
    colorScheme: scheme,
    bypassCSP: true,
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

const PAGES = [
  { path: "/", heading: "Your study guide, inside the AI you already use." },
  { path: "/help", heading: "Help" },
  { path: "/privacy", heading: "Privacy" }
] as const;

for (const scheme of ["light", "dark"] as const) {
  for (const width of [1280, 375]) {
    for (const { path, heading } of PAGES) {
      test(`signed-out ${path} loads with no serious axe violations (${scheme}, ${width}px)`, async () => {
        test.setTimeout(120_000);
        const page = await themedPage(scheme, width);
        await page.goto(`${base}${path}`);
        await expect(page.getByRole("heading", { name: heading, level: 1 })).toBeVisible();
        await expectNoSeriousAxe(page);
        await page.context().close();
      });
    }
  }
}

test("the landing page carries the connect guides with honest statuses and a working copy button", async () => {
  test.setTimeout(120_000);
  const context = await browser.newContext({
    colorScheme: "light",
    bypassCSP: true,
    permissions: ["clipboard-read", "clipboard-write"]
  });
  const page = await context.newPage();
  await page.goto(`${base}/`);
  await expect(page.getByRole("heading", { name: "Your study guide, inside the AI you already use." })).toBeVisible();

  // The demo slot is a placeholder: no invented video URL, no embed.
  await expect(page.getByText("Demo video — coming soon")).toBeVisible();
  await expect(page.locator("iframe")).toHaveCount(0);
  await expect(page.locator('a[href*="youtube"]')).toHaveCount(0);

  // Anchor navigation reaches Connect.
  await page.getByRole("link", { name: "Connect to your AI" }).first().click();
  await expect(page).toHaveURL(/#connect$/);
  await expect(page.locator("#connect")).toBeVisible();

  // Statuses match docs/clients.md as rendered: connected is not verified, Gemini is parked.
  const connect = page.locator("#connect");
  await expect(connect).toContainText("Connected");
  await expect(connect).toContainText("Not available yet");
  await expect(connect).toContainText("Verified");
  await expect(connect).toContainText("Untested");
  await expect(page.locator('#connect input[aria-label="Hosted MCP URL"]')).toHaveValue(
    "https://keystone.nryn.dev/mcp"
  );
  // Every client card has its own copy button (inside its collapsed Set up details, so
  // counted in the DOM rather than the accessibility tree).
  expect(await page.locator("#connect .card .copy-btn").count()).toBe(11);

  // The section copy field copies and announces. (Located by its field, not its name:
  // a successful copy renames the button to "Copied".)
  const copyButton = page.locator("#connect .copy-field button");
  await copyButton.click();
  await expect(copyButton).toHaveText("Copied");
  await expect(page.locator("#connect [role=status]").first()).toContainText("Copied");
  await context.close();
});

test("a trailing slash on /help keeps the public chrome (the server allows /help/)", async () => {
  test.setTimeout(120_000);
  const page = await themedPage("light", 1280);
  await page.goto(`${base}/help/`);
  await expect(page.getByRole("heading", { name: "Help", level: 1 })).toBeVisible();
  // Public chrome: the footer (present only on public pages) and the centre nav.
  await expect(page.locator("footer").getByRole("link", { name: "Privacy" })).toBeVisible();
  await page.context().close();
});

const TOOL_NAMES = [
  "add_concepts",
  "add_material",
  "add_questions",
  "at_risk",
  "due_for_review",
  "get_question",
  "grade_free_text",
  "help",
  "link_concepts",
  "merge_concepts",
  "next_to_study",
  "progress",
  "recall",
  "remove_concept",
  "restore_concept",
  "submit_answer",
  "unlink_concepts",
  "why",
];

test("the tool reference on /help lists every tool, and the landing page expands to all of them", async () => {
  test.setTimeout(120_000);
  const page = await themedPage("light", 1280);
  await page.goto(`${base}/help#tools`);
  await expect(page.getByRole("heading", { name: "Tool reference" })).toBeVisible();
  for (const name of TOOL_NAMES) {
    await expect(page.locator(`#tools td.num`, { hasText: name }).first()).toBeVisible();
  }
  await page.goto(`${base}/`);
  await page.getByText(/Show all 18 tools/).click();
  await expect(page.getByRole("cell", { name: "why", exact: true })).toBeVisible();
  // The query excerpts are verbatim from the named query files (queries/*.cypher):
  // distinctive lines from next_to_study and questions_evidence must be present as shown.
  const how = page.locator("#how-it-works");
  await expect(how).toContainText("OPTIONAL MATCH (c)-[:REQUIRES]->(p:Concept)");
  await expect(how).toContainText("WHERE all(p IN prereqs WHERE p.status = 'mastered')");
  await expect(how).toContainText("a.correct AS correct, a.answered_at AS answered_at, a.day AS day");
  // And none of the earlier invented snippet text is back alongside the verbatim lines:
  // no unbounded walk, no invented correct filter, no invented day count.
  const howText = await how.innerText();
  for (const invented of ["[:REQUIRES*", "*1..", "a.correct = true", "count(DISTINCT a.day"]) {
    expect(howText, `invented snippet text resurfaced: ${invented}`).not.toContain(invented);
  }
  await page.context().close();
});
