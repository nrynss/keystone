import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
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

async function expectUniqueLandmarks(page: Page) {
  await page.addScriptTag({ content: axeSource });
  const violations = await page.evaluate(async () => {
    const axe = (window as unknown as { axe: { run: () => Promise<{ violations: { id: string }[] }> } }).axe;
    return (await axe.run()).violations.filter((v) => v.id === "landmark-unique").length;
  });
  expect(violations).toBe(0);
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
        await expectUniqueLandmarks(page);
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

  // The hero is a real sample map, with no placeholder or embedded player.
  await expect(page.locator(".hero-graph svg")).toBeVisible();
  await expect(page.getByText("Demo video — coming soon")).toHaveCount(0);
  await expect(page.locator("iframe")).toHaveCount(0);
  // The demo video is a plain link to the real upload, never an embedded player.
  await expect(page.locator('a[href*="youtube"]')).toHaveCount(1);
  await expect(page.locator('a[href*="youtube"]')).toHaveAttribute("href", "https://www.youtube.com/watch?v=QgnVWNNPsdo");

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
  await page.goto(`${base}/help#client-guides`);
  await expect(page.locator('#client-guides input[aria-label="Hosted MCP URL"]')).toHaveValue(
    "https://keystone.nryn.dev/mcp"
  );
  // Every client card has its own copy button (inside its collapsed Set up details, so
  // counted in the DOM rather than the accessibility tree).
  expect(await page.locator("#client-guides .card .copy-btn").count()).toBe(11);

  // The section copy field copies and announces. (Located by its field, not its name:
  // a successful copy renames the button to "Copied".)
  const copyButton = page.locator("#client-guides .copy-field button");
  await copyButton.click();
  await expect(copyButton).toHaveText("Copied");
  await expect(page.locator("#client-guides [role=status]").first()).toContainText("Copied");
  await context.close();
});

test("email sign-in is claimed only when this server has it configured (#74)", async () => {
  test.setTimeout(120_000);
  const page = await themedPage("light", 1280);
  // The demo has email sign-in on (its `/auth/config` says so): the claims are there.
  await page.goto(`${base}/`);
  await expect(page.getByRole("heading", { name: "Works with your AI" })).toBeVisible();
  await expect(page.locator("#connect")).toContainText("or an emailed code");
  await page.goto(`${base}/help`);
  await expect(page.getByText(/the sign-in page offers both/)).toBeVisible();
  await page.goto(`${base}/privacy`);
  await expect(page.getByRole("heading", { name: "Emailed sign-in codes" })).toBeVisible();

  // With the config reporting email off, none of those claims remain: GitHub-only wording.
  await page.route("**/auth/config", (route) =>
    route.fulfill({
      contentType: "application/json",
      body: JSON.stringify({ github: true, email: false })
    })
  );
  await page.goto(`${base}/`);
  await expect(page.getByRole("heading", { name: "Works with your AI" })).toBeVisible();
  await expect(page.locator("#connect")).toContainText("sign in with GitHub");
  await expect(page.locator("#connect")).not.toContainText("emailed code");
  await page.goto(`${base}/help`);
  await expect(page.getByRole("heading", { name: "Help", level: 1 })).toBeVisible();
  await expect(page.getByText(/one-time code emailed to you/)).toHaveCount(0);
  await expect(
    page.getByRole("heading", { name: "Are my GitHub and email records the same?" })
  ).toHaveCount(0);
  await page.goto(`${base}/privacy`);
  await expect(page.getByRole("heading", { name: "Privacy", level: 1 })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Emailed sign-in codes" })).toHaveCount(0);
  expect(await page.locator("body").innerText()).not.toContain("For an email account");
  await page.context().close();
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
  await page.goto(`${base}/help#client-guides`);
  await expect(page.locator("#client-guides")).toContainText("Client Identifier Metadata Document (CIMD)");
  await expect(page.locator("#troubleshooting")).toContainText("read-only progress");
  await expect(page.locator("#troubleshooting")).not.toContainText("Register the client yourself");
  await expect(page.locator("#troubleshooting")).not.toContainText("User-Defined OAuth Client");
  await page.goto(`${base}/help#tools`);
  await expect(page.getByRole("heading", { name: "Tool reference" })).toBeVisible();
  for (const name of TOOL_NAMES) {
    await expect(page.locator(`#tools td.num`, { hasText: name }).first()).toBeVisible();
  }
  await expect(page.locator("#tools td:first-child .tool-mode")).toHaveCount(await page.locator("#tools tbody tr").count());
  for (const [name, mode] of [["at_risk", "Read-only"], ["add_concepts", "Writes"], ["due_for_review", "Writes"]]) {
    const toolName = page.locator("#tools td:first-child .tool-name").getByText(name, { exact: true });
    await expect(toolName.locator("xpath=ancestor::tr").locator(".tool-mode")).toHaveText(mode);
  }
  await expectUniqueLandmarks(page);
  await page.context().close();
});

test("the mobile navigation opens by keyboard, returns focus on Escape, and focuses hash targets", async () => {
  const page = await themedPage("light", 375);
  await page.goto(`${base}/`);
  const menu = page.getByRole("button", { name: "Sections menu" });
  await menu.focus();
  await page.keyboard.press("Enter");
  await expect(menu).toHaveAttribute("aria-expanded", "true");
  await expect(page.getByRole("navigation", { name: "Sections" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(menu).toHaveAttribute("aria-expanded", "false");
  await expect(menu).toBeFocused();
  await page.keyboard.press("Enter");
  await page.getByRole("link", { name: "Connect", exact: true }).click();
  await expect(page).toHaveURL(/#connect$/);
  await expect(page.locator("#connect")).toBeFocused();
  await expect(page.locator('nav[aria-label="Sections"] a[href="/#connect"]')).toHaveAttribute("aria-current", "location");
  await expect(page.getByRole("navigation", { name: "Sections" })).toBeHidden();
  await page.context().close();
});

test("the hero map shows the real sample topics with arrows and stays non-interactive (#72)", async () => {
  test.setTimeout(120_000);
  const page = await themedPage("light", 1280);
  await page.goto(`${base}/`);
  await expect(page.getByRole("heading", { name: "Your study guide, inside the AI you already use." })).toBeVisible();
  const hero = page.locator(".hero-graph");
  // The four real sample-guide topics, names visible in the compact nodes (#46 data).
  await expect(hero.locator('[data-testid^="graph-node-"]')).toHaveCount(4);
  for (const [id, name] of [
    ["fractions", "Fractions"],
    ["ratios", "Ratios"],
    ["decimals", "Decimals"],
    ["percent", "Percentages"]
  ] as const) {
    await expect(hero.getByTestId(`graph-node-${id}`)).toContainText(name);
    await expect(hero.getByTestId(`graph-node-${id}`)).toHaveAttribute("data-risk", "false");
  }
  // All four shown topics are mastered in the sample guide.
  await expect(hero.getByTestId("graph-node-fractions")).toHaveAttribute(
    "aria-label",
    "Fractions: Mastered, needed by 9 other topics"
  );
  await expect(hero.getByTestId("graph-node-percent")).toHaveAttribute(
    "aria-label",
    "Percentages: Mastered, needed by 1 other topic"
  );
  // Four prerequisite edges, each with an arrowhead marker.
  const arrows = hero.locator("path.edge");
  await expect(arrows).toHaveCount(4);
  for (const attr of await arrows.evaluateAll((els) => els.map((e) => e.getAttribute("marker-end")))) {
    expect(attr).toMatch(/^url\(#.+\)$/);
  }
  await expect(hero.locator("marker")).toHaveCount(1);
  // Non-interactive stays non-interactive: no links, no focusable nodes.
  await expect(hero.locator("a")).toHaveCount(0);
  const focusable = await hero
    .locator('[data-testid^="graph-node-"]')
    .evaluateAll((els) => els.filter((el) => el.hasAttribute("tabindex") || el.tagName.toLowerCase() === "a").length);
  expect(focusable).toBe(0);
  await page.context().close();
});

/**
 * Captures the landing hero map under `docs/media/topic-map/` (#72), light and
 * dark at 1280px and 375px. Skipped unless TOPIC_MAP_SCREENSHOTS=1:
 * `TOPIC_MAP_SCREENSHOTS=1 npx playwright test e2e/landing.spec.ts -g "capture topic map landing"`.
 */
const topicMapShotsDir = fileURLToPath(new URL("../../docs/media/topic-map/", import.meta.url));

for (const scheme of ["light", "dark"] as const) {
  for (const width of [1280, 375]) {
    test(`capture topic map landing ${scheme}-${width}`, async () => {
      test.setTimeout(120_000);
      test.skip(!process.env.TOPIC_MAP_SCREENSHOTS, "set TOPIC_MAP_SCREENSHOTS=1 to capture docs/media/topic-map");
      const page = await themedPage(scheme, width);
      await page.goto(`${base}/`);
      const hero = page.locator(".hero-graph");
      await expect(hero.getByTestId("graph-node-fractions")).toContainText("Fractions");
      mkdirSync(topicMapShotsDir, { recursive: true });
      await hero.screenshot({ path: join(topicMapShotsDir, `landing-${scheme}-${width}.png`) });
      await page.context().close();
    });
  }
}
