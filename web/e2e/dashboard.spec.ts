import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "@playwright/test";

const demo = fileURLToPath(new URL("../../target/debug/examples/dashboard_demo", import.meta.url));
const axeSource = readFileSync(fileURLToPath(new URL("../node_modules/axe-core/axe.min.js", import.meta.url)), "utf8");

let server: ChildProcessWithoutNullStreams;
let base: string;

test.beforeAll(async () => {
  // Port 0, and bounded by `timeout` so the server dies whatever happens to this process.
  server = spawn("timeout", ["120", demo, "127.0.0.1:0"]);
  base = await new Promise<string>((resolve, reject) => {
    let log = "";
    server.stderr.on("data", (chunk: Buffer) => {
      log += chunk.toString();
      const m = /dashboard on (http:\/\/\S+)\n/.exec(log);
      if (m) resolve(m[1]);
    });
    server.on("exit", () => reject(new Error(`demo server exited early:\n${log}`)));
  });
});

test.afterAll(() => {
  server.stdin.end(); // the demo's writer loop ends; `timeout` reaps the rest
  server.kill("SIGTERM");
});

/** The demo server records an answer and publishes it on the change feed for each stdin line. */
const submitAnswer = () => server.stdin.write("answer\n");

const watchProblems = (page: Page) => {
  const problems: string[] = [];
  page.on("console", (m) => m.type() === "error" && problems.push(m.text()));
  page.on("pageerror", (e) => problems.push(String(e)));
  return problems;
};

test("loads a student's data and updates without a reload after an answer", async ({ page }) => {
  const problems = watchProblems(page);
  await page.goto(`${base}/students/ann`);

  await expect(page.getByRole("heading", { name: "ann", level: 1 })).toBeVisible();
  await expect(page.getByTestId("concept-fractions")).toContainText("Fractions");
  await expect(page.getByTestId("concept-ratios")).toContainText("not started");
  await expect(page.getByTestId("count-not_started")).toHaveText("2");
  await expect(page.getByRole("heading", { name: "Study next" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "At risk and due" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Progress over time" })).toBeVisible();
  await expect(page.getByTestId("answers-total")).toHaveText("0");
  await expect(page.getByRole("status")).toContainText("Live");

  // A marker on the window proves the page was not reloaded or navigated.
  await page.evaluate(() => ((window as unknown as { marker: number }).marker = 42));

  submitAnswer();
  await expect(page.getByTestId("answers-total")).toHaveText("1");
  await expect(page.getByTestId("answer-a1")).toContainText("0.4");
  await expect(page.getByTestId("answer-a1")).toContainText("keystone");
  await expect(page.getByTestId("answer-a1")).toContainText("incorrect");

  submitAnswer();
  await expect(page.getByTestId("answers-total")).toHaveText("2");
  await expect(page.getByTestId("answer-a2")).toContainText("correct");

  expect(await page.evaluate(() => (window as unknown as { marker: number }).marker)).toBe(42);
  expect(problems).toEqual([]);
});

test("selecting a concept shows its prerequisites, and a client route survives a reload", async ({ page }) => {
  await page.goto(`${base}/students/ann`);
  await page.getByRole("link", { name: "Ratios", exact: true }).click();
  await expect(page).toHaveURL(/concept=ratios/);
  await expect(page.getByRole("heading", { name: "Ratios", level: 2 })).toBeVisible();
  await expect(page.getByText("Rests on", { exact: true })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Why this status" })).toBeVisible();
  await expect(page.getByText(/distinct questions/)).toBeVisible();
  await expect(page.getByRole("link", { name: "Fractions", exact: true }).nth(1)).toBeVisible();
  await page.reload();
  await expect(page.getByRole("heading", { name: "Ratios", level: 2 })).toBeVisible();
});

test("an unknown student shows a not-found message, not a crash", async ({ page }) => {
  await page.goto(`${base}/students/nobody`);
  await expect(page.getByTestId("failure")).toContainText("No student called");
});

test("the three-state theme paints before first paint and persists", async ({ page }) => {
  await page.goto(`${base}/students/ann`);
  const html = page.locator("html");
  await page.getByRole("button", { name: "dark" }).click();
  await expect(html).toHaveAttribute("data-theme", "dark");
  await page.reload();
  await expect(html).toHaveAttribute("data-theme", "dark");
  await page.getByRole("button", { name: "light" }).click();
  await expect(html).toHaveAttribute("data-theme", "light");
  await page.getByRole("button", { name: "system" }).click();
  await expect(html).not.toHaveAttribute("data-theme", /.+/);
});

for (const scheme of ["light", "dark"] as const) {
  // axe is injected as an inline script, which the page's CSP (rightly) refuses.
  test.describe(`axe, ${scheme}`, () => {
  test.use({ bypassCSP: true });
  test(`axe finds no serious violation in the ${scheme} theme`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme });
    await page.goto(`${base}/students/ann?concept=ratios`);
    await expect(page.getByTestId("concept-fractions")).toBeVisible();
    await expect(page.getByRole("heading", { name: "Ratios", level: 2 })).toBeVisible();
    await page.addScriptTag({ content: axeSource });
    const violations = await page.evaluate(async () => {
      const axe = (window as unknown as { axe: { run: () => Promise<{ violations: { id: string; impact: string; nodes: unknown[] }[] }> } }).axe;
      const result = await axe.run();
      return result.violations
        .filter((v) => v.impact === "serious" || v.impact === "critical")
        .map((v) => `${v.id}: ${v.nodes.length} node(s)`);
    });
    expect(violations).toEqual([]);
  });
  });
}

test("graph marks mastered dependents after a real slip without reload", async ({ page }, testInfo) => {
  await page.goto(`${base}/students/graph-demo`);
  await expect(page.getByRole("status")).toContainText("Live");
  const prerequisite = page.getByTestId("graph-node-fractions");
  const dependent = page.getByTestId("graph-node-ratios");
  await expect(dependent).toHaveAttribute("data-risk", "false");
  await page.evaluate(() => ((window as unknown as { marker: number }).marker = 17));
  server.stdin.write("slip\n");
  await expect(prerequisite).toHaveAttribute("aria-label", /slipped/);
  await expect(dependent).toHaveAttribute("data-risk", "true");
  await expect(page.getByTestId("graph-node-rates")).toHaveAttribute("data-risk", "true");
  await expect(page.getByTestId("graph-node-decimals")).toHaveAttribute("data-risk", "true");
  await expect(dependent).toHaveAccessibleName("Ratios At risk, mastered, 1 dependents");
  // Both same-depth nodes, including the bottom row, must fit entirely inside the SVG viewBox.
  for (const id of ["ratios", "decimals"]) {
    const bounds = await page.getByTestId(`graph-node-${id}`).evaluate(el => {
      const svg = (el as SVGElement).ownerSVGElement!;
      const bottom = svg.viewBox.baseVal.y + svg.viewBox.baseVal.height;
      return Array.from(el.querySelectorAll("text"), text => {
        const box = text.getBBox();
        return { top: box.y, bottom: box.y + box.height, viewBottom: bottom };
      });
    });
    expect(bounds).toHaveLength(2);
    for (const box of bounds) {
      expect(box.top).toBeGreaterThanOrEqual(0);
      expect(box.bottom).toBeLessThanOrEqual(box.viewBottom);
    }
  }
  expect(await page.evaluate(() => (window as unknown as { marker: number }).marker)).toBe(17);
  await page.getByRole("heading", { name: "Concept graph" }).locator("..").screenshot({ path: process.env.GRAPH_SCREENSHOT ?? testInfo.outputPath("concept-graph-slip.png") });
  await dependent.focus();
  await expect(dependent).toBeFocused();
  await dependent.press("Enter");
  await expect(page).toHaveURL(/concept=ratios/);
});

test("graph remains usable on a narrow screen in both themes", async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 812 });
  await page.goto(`${base}/students/graph-demo`);
  const graph = page.getByRole("region", { name: "Scrollable concept graph" });
  await expect(page.getByTestId("graph-node-rates")).toHaveAttribute("data-risk", "true");
  expect(await graph.evaluate(el => el.scrollWidth > el.clientWidth)).toBe(true);
  await graph.focus();
  await page.keyboard.press("ArrowRight");
  await expect.poll(() => graph.evaluate(el => el.scrollLeft)).toBeGreaterThan(0);
  for (const theme of ["light", "dark"]) {
    await page.getByRole("button", { name: theme, exact: true }).click();
    await expect(page.getByTestId("graph-node-ratios")).toContainText("At risk");
    await expect(page.getByTestId("graph-node-fractions")).toContainText("slipped");
  }
});
