import { spawn, spawnSync, type ChildProcessWithoutNullStreams } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "@playwright/test";
import type { AnswersResponse, ConceptDetail, ConceptsResponse, Panels } from "../src/lib/types";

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

/**
 * Internal words banned from the student page's default view, in ONE list (docs/dashboard.md).
 * Scoped precisely so legitimate text does not false-positive:
 * - the brand "Keystone" (header, page title, the assistant call to action) is allowed; the
 *   banned form is "grader" and the grader label phrase "grader keystone" — bare "keystone"
 *   in an answer row is caught by the "grader" entry because the old column was labelled so;
 * - "evidence" is banned in the page chrome. User data (topic names, materials, typed
 *   answers) may legitimately contain the word, so this test runs on the demo students,
 *   whose seeded names, prompts and answers contain none of these words (see fixtures in
 *   examples/dashboard_demo.rs: Fractions, Ratios, Decimals, Rates; "What is 1/2…"; 0.4/0.5);
 * - "practising" is a student word and a group label, so it stays; snake_case internals
 *   (`not_started`, …) are banned instead.
 * The "Show the query" entry applies to the default view only: with the developer toggle
 * on, query disclosures are expected to appear.
 */
const BANNED_TERMS: { label: string; pattern: RegExp }[] = [
  { label: "rests on", pattern: /rests on/i },
  { label: "slipped/slipping", pattern: /slipp(?:ed|ing)/i },
  { label: "evidence", pattern: /evidence/i },
  { label: "grader", pattern: /grader/i },
  { label: "grader keystone", pattern: /grader\s*keystone/i },
  { label: "at risk / at-risk", pattern: /at[-\s]risk/i },
  { label: "load-bearing", pattern: /load[-\s]bearing/i },
  { label: "Show the query (default view)", pattern: /show the query/i },
  { label: "store timezone", pattern: /store timezone/i },
  { label: "Keystone process (failure chrome)", pattern: /keystone process/i },
  { label: "snake_case internals", pattern: /\b[a-z]+(?:_[a-z]+)+\b/ }
];

const expectNoBannedTerms = async (page: Page) => {
  const text = await page.locator("body").innerText();
  for (const { label, pattern } of BANNED_TERMS) {
    expect(pattern.test(text), `${label} found in default view:\n${text}`).toBe(false);
  }
};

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
  // Wait for the snapshot (the h1 is in the static shell) before reading section order.
  await expect(page.getByTestId("today-sentence")).toBeVisible();
  // Sections in student order: today, topics, unlocks, map, history (no detail selected yet).
  expect(
    await page.locator("main > section").evaluateAll((els) => els.map((e) => e.getAttribute("aria-labelledby")))
  ).toEqual(["today-h", "topics-h", "unlocks-h", "map-h", "answers-h"]);
  await expect(page.getByTestId("today-sentence")).toHaveText("You have 1 topic to answer today.");
  await expect(page.getByTestId("today-fractions")).toContainText("3 more days to master Fractions");
  await expect(page.getByText("Open your assistant and say Keystone review.", { exact: true })).toBeVisible();
  await expect(page.getByTestId("concept-fractions")).toContainText("Fractions");
  await expect(page.getByTestId("concept-fractions")).toHaveAttribute("data-group", "ready");
  await expect(page.getByTestId("concept-fractions")).toContainText("Not started yet");
  await expect(page.getByTestId("concept-fractions")).toContainText("Score 0/8 · Days 0/3 · Questions 0/2");
  await expect(page.getByTestId("concept-ratios")).toHaveAttribute("data-group", "not-ready");
  await expect(page.getByTestId("concept-ratios")).toContainText("Master Fractions first.");
  await expect(page.getByTestId("answers-total")).toHaveText("0");
  await expect(page.getByText(/No answers yet\. Your answers will appear here/)).toBeVisible();
  await expect(page.getByRole("status")).toContainText("Live");
  // No query disclosures in the default view.
  await expect(page.locator("summary")).toHaveCount(0);

  // A marker on the window proves the page was not reloaded or navigated.
  await page.evaluate(() => ((window as unknown as { marker: number }).marker = 42));

  submitAnswer();
  await expect(page.getByTestId("answers-total")).toHaveText("1");
  await expect(page.getByTestId("answer-a1")).toContainText("0.4");
  await expect(page.getByTestId("answer-a1")).not.toContainText("keystone");
  await expect(page.getByTestId("answer-a1")).toContainText("incorrect");

  submitAnswer();
  await expect(page.getByTestId("answers-total")).toHaveText("2");
  await expect(page.getByTestId("answer-a2")).toContainText("correct");
  // One correct answer on one day: the checklist moves to score 3/8, days 1/3, questions
  // 1/2. (The demo records answers without running the mastery write path, so the stored
  // status word itself does not move here as it would in a real session.)
  await expect(page.getByTestId("concept-fractions")).toContainText("Score 3/8 · Days 1/3 · Questions 1/2");

  expect(await page.evaluate(() => (window as unknown as { marker: number }).marker)).toBe(42);
  expect(problems).toEqual([]);
});

test("a hidden tab polls nothing, and becoming visible refetches at once (#87)", async ({ page }) => {
  await page.goto(`${base}/students/ann`);
  await expect(page.getByTestId("today-sentence")).toBeVisible();
  const panelsRequests: string[] = [];
  page.on("request", (req) => {
    if (req.url().includes("/panels")) panelsRequests.push(req.url());
  });
  const totalBefore = Number(await page.getByTestId("answers-total").innerText());
  // The app reads document.visibilityState; override it (and fire the event a real tab
  // switch fires) rather than emulating at the browser level.
  const setVisibility = (visibilityState: string) =>
    page.evaluate((state) => {
      Object.defineProperty(document, "visibilityState", { configurable: true, get: () => state });
      document.dispatchEvent(new Event("visibilitychange"));
    }, visibilityState);
  try {
    await setVisibility("hidden");
    await expect
      .poll(() => page.evaluate(() => document.visibilityState))
      .toBe("hidden");
    const panelsBefore = panelsRequests.length;
    submitAnswer();
    // Long enough for the 100 ms debounce plus a fetch round-trip, had one fired.
    await page.waitForTimeout(1000);
    expect(panelsRequests.length).toBe(panelsBefore);
    await expect(page.getByTestId("answers-total")).toHaveText(String(totalBefore));

    await setVisibility("visible");
    await expect
      .poll(() => page.evaluate(() => document.visibilityState))
      .toBe("visible");
    await expect(page.getByTestId("answers-total")).toHaveText(String(totalBefore + 1));
    expect(panelsRequests.length).toBeGreaterThan(panelsBefore);
  } finally {
    await setVisibility("visible").catch(() => {});
  }
});

test("selecting a concept shows what it needs first, and a client route survives a reload", async ({ page }) => {
  await page.goto(`${base}/students/ann`);
  await page.getByRole("link", { name: "Ratios", exact: true }).first().click();
  await expect(page).toHaveURL(/concept=ratios/);
  await expect(page.getByRole("heading", { name: "Ratios", level: 2 })).toBeVisible();
  const detail = page.locator('section[aria-labelledby="detail-h"]');
  await expect(detail.getByText("Needed first", { exact: true })).toBeVisible();
  await expect(detail.getByText(/Master Fractions first/)).toBeVisible();
  await expect(detail.getByText(/Score 0\/8 · Days 0\/3 · Questions 0\/2/)).toBeVisible();
  await expect(detail.getByRole("link", { name: "Fractions", exact: true })).toBeVisible();
  await page.reload();
  await expect(page.getByRole("heading", { name: "Ratios", level: 2 })).toBeVisible();
});

test("an unknown student shows a not-found message, not a crash", async ({ page }) => {
  await page.goto(`${base}/students/nobody`);
  await expect(page.getByTestId("failure")).toContainText("No student called");
});

test("the three-state theme paints before first paint and persists", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light" });
  await page.goto(`${base}/students/ann`);
  const html = page.locator("html");
  const toggle = page.getByRole("button", { name: /^Theme:/ });
  await toggle.click();
  await expect(html).toHaveAttribute("data-theme", "dark");
  await page.reload();
  await expect(html).toHaveAttribute("data-theme", "dark");
  await toggle.click();
  await expect(html).toHaveAttribute("data-theme", "light");
  await toggle.click();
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
  // Mastered topics show a complete checklist (graph-demo starts fully mastered).
  await expect(page.getByTestId("concept-ratios")).toContainText("complete");
  await page.evaluate(() => ((window as unknown as { marker: number }).marker = 17));
  server.stdin.write("slip\n");
  await expect(prerequisite).toHaveAttribute("aria-label", /Needs practice again/);
  await expect(dependent).toHaveAttribute("data-risk", "true");
  await expect(page.getByTestId("graph-node-rates")).toHaveAttribute("data-risk", "true");
  await expect(page.getByTestId("graph-node-decimals")).toHaveAttribute("data-risk", "true");
  await expect(dependent).toHaveAccessibleName("Ratios: worth rechecking, Mastered, needed by 1 other topic");
  await expect(page.getByTestId("concept-fractions")).toContainText("Needs practice again");
  await expect(page.getByTestId("concept-ratios")).toContainText("Worth rechecking");
  // The worth-rechecking ring is a distinct element behind the node (#72), present
  // on the marked dependents and absent on the slipped prerequisite itself.
  await expect(dependent.locator(".risk-ring")).toHaveCount(1);
  await expect(page.getByTestId("graph-node-rates").locator(".risk-ring")).toHaveCount(1);
  await expect(prerequisite.locator(".risk-ring")).toHaveCount(0);
  // Every prerequisite edge carries an arrowhead pointing prerequisite -> dependent.
  const mapPaths = page.locator('section[aria-labelledby="map-h"] path.edge');
  await expect(mapPaths).toHaveCount(3);
  for (const attr of await mapPaths.evaluateAll((els) => els.map((e) => e.getAttribute("marker-end")))) {
    expect(attr).toMatch(/^url\(#.+\)$/);
  }
  await expect(page.locator('section[aria-labelledby="map-h"] marker')).toHaveCount(1);
  // Both same-depth nodes, including the bottom row, must fit entirely inside the SVG viewBox.
  for (const id of ["ratios", "decimals"]) {
    const box = await page.getByTestId(`graph-node-${id}`).evaluate(el => {
      const svg = (el as SVGElement).ownerSVGElement!;
      const bounds = (el as unknown as SVGGraphicsElement).getBBox();
      return {
        top: bounds.y, left: bounds.x,
        bottom: bounds.y + bounds.height, right: bounds.x + bounds.width,
        viewBottom: svg.viewBox.baseVal.height, viewRight: svg.viewBox.baseVal.width
      };
    });
    expect(box.top).toBeGreaterThanOrEqual(0);
    expect(box.left).toBeGreaterThanOrEqual(0);
    expect(box.bottom).toBeLessThanOrEqual(box.viewBottom);
    expect(box.right).toBeLessThanOrEqual(box.viewRight);
  }
  expect(await page.evaluate(() => (window as unknown as { marker: number }).marker)).toBe(17);
  await page.getByRole("heading", { name: "The map" }).locator("..").screenshot({ path: process.env.GRAPH_SCREENSHOT ?? testInfo.outputPath("concept-graph-slip.png") });
  await dependent.focus();
  await expect(dependent).toBeFocused();
  // Focus highlights the topic's direct neighbours and dims the rest (#72):
  // Fractions (needed first) and Rates (needs it) stay lit, Decimals dims.
  await expect.poll(() => prerequisite.evaluate((el) => el.classList.contains("dim"))).toBe(false);
  await expect.poll(() => page.getByTestId("graph-node-decimals").evaluate((el) => el.classList.contains("dim"))).toBe(true);
  await expect
    .poll(() =>
      page
        .locator('path.edge[data-source="fractions"][data-target="decimals"]')
        .evaluate((el) => el.classList.contains("dim"))
    )
    .toBe(true);
  await expect
    .poll(() =>
      page.locator('path.edge[data-source="fractions"][data-target="ratios"]').evaluate((el) => el.classList.contains("dim"))
    )
    .toBe(false);
  await dependent.press("Enter");
  await expect(page).toHaveURL(/concept=ratios/);
});

test("graph remains usable on a narrow screen in both themes", async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 812 });
  await page.goto(`${base}/students/graph-demo`);
  const graph = page.getByRole("region", { name: "Scrollable topic map" });
  await expect(page.getByTestId("graph-node-rates")).toHaveAttribute("data-risk", "true");
  expect(await graph.evaluate(el => el.scrollWidth > el.clientWidth)).toBe(true);
  await graph.focus();
  await page.keyboard.press("ArrowRight");
  await expect.poll(() => graph.evaluate(el => el.scrollLeft)).toBeGreaterThan(0);
  for (const _ of [0, 1]) {
    await page.getByRole("button", { name: /^Theme:/ }).click();
    // Status words moved off the nodes (#72): they live in the accessible name
    // (and hover title), which keeps the plain wording in both themes.
    await expect(page.getByTestId("graph-node-ratios")).toHaveAccessibleName(
      "Ratios: worth rechecking, Mastered, needed by 1 other topic"
    );
    await expect(page.getByTestId("graph-node-fractions")).toHaveAccessibleName(/Needs practice again/);
    await expect(page.getByTestId("graph-node-ratios").locator("title")).toContainText("worth rechecking");
  }
});


test("the developer toggle reveals every panel's named reads, and is remembered", async ({ page }) => {
  await page.goto(`${base}/students/ann?concept=fractions`);
  await expect(page.getByRole("heading", { name: "Fractions", level: 2 })).toBeVisible();
  // Off by default: no query disclosure anywhere on the page.
  await expect(page.locator("summary")).toHaveCount(0);
  await page.getByLabel("Show developer details").check();
  for (const id of ["today-h", "topics-h", "detail-h", "map-h", "answers-h"]) {
    const section = page.locator(`section[aria-labelledby="${id}"]`);
    for (const toggle of await section.locator("summary").all()) await toggle.click();
    await expect(section.locator("pre").first()).toContainText("relate --database samples/algebra.rl --read-only --max-rows 0");
  }
  const detail = page.locator('section[aria-labelledby="detail-h"]');
  await expect(detail.locator("pre").first()).toContainText(`id="fractions"`);
  await expect(page.locator('section[aria-labelledby="today-h"]')).toContainText("due_for_review");
  // Remembered per browser: a reload keeps the disclosures, unchecking hides them again.
  await page.reload();
  await expect(page.locator("summary").first()).toBeVisible();
  await page.getByLabel("Show developer details").uncheck();
  await expect(page.locator("summary")).toHaveCount(0);
});

test("rendered queries reproduce the sample guide source rows", async ({ page, request }) => {
  test.skip(!process.env.RELATE_CLI, "Set RELATE_CLI to the directory containing the Relate 1.6 executable");
  await page.goto(`${base}/students/query-demo?concept=fractions`);
  await expect(page.locator('section[aria-labelledby="detail-h"] h2')).toHaveText("Fractions");
  await page.getByLabel("Show developer details").check();
  for (const toggle of await page.locator("details summary").all()) await toggle.click();
  const commands: Record<string, string> = {};
  for (const heading of await page.locator("details[open] h4").all()) {
    const name = await heading.innerText();
    commands[name] ??= await heading.locator("+ pre code").innerText();
  }
  for (const heading of await page.locator('section[aria-labelledby="detail-h"] details h4').all()) {
    commands[await heading.innerText()] = await heading.locator("+ pre code").innerText();
  }
  const copy = mkdtempSync(join(tmpdir(), "keystone-query-"));
  try {
    mkdirSync(join(copy, "samples"));
    copyFileSync(fileURLToPath(new URL("../../samples/algebra.rl", import.meta.url)), join(copy, "samples/algebra.rl"));
    const replayed = new Map<string, Record<string, unknown>[]>();
    const execute = (command: string): Record<string, unknown>[] => {
      const previous = replayed.get(command);
      if (previous) return previous;
      const result = spawnSync("/bin/sh", ["-c", command], {
        cwd: copy,
        env: { ...process.env, RELATE_AGENT_MODE: "0", PATH: `${process.env.RELATE_CLI}:${process.env.PATH}` },
        encoding: "utf8"
      });
      expect(result.status, `${command}\n${result.stderr}`).toBe(0);
      const parsed = result.stdout.trim().split("\n").filter(Boolean).map(line => JSON.parse(line));
      replayed.set(command, parsed);
      return parsed;
    };
    const rows = (name: string) => {
      expect(commands[name], name).toBeTruthy();
      return execute(commands[name]);
    };
    for (const command of await page.locator("details[open] pre code").allTextContents()) {
      execute(command);
    }

    const concepts: ConceptsResponse = await (await request.get(`${base}/api/students/query-demo/concepts`)).json();
    const detail: ConceptDetail = await (await request.get(`${base}/api/students/query-demo/concepts/fractions`)).json();
    const answers: AnswersResponse = await (await request.get(`${base}/api/students/query-demo/answers?limit=100`)).json();
    const panels: Panels = await (await request.get(`${base}/api/students/query-demo/panels?concept=fractions`)).json();
    expect(rows("list_concepts").map(r => r.id)).toEqual(concepts.concepts.map(r => r.id));
    expect(rows("list_requires")).toEqual(concepts.edges);
    expect(rows("read_concept")[0].id).toBe(detail.concept.id);
    expect(rows("concept_history").map(r => r.id)).toEqual(detail.history.map(r => r.id));
    expect(rows("due_for_review").map(r => r.id)).toEqual(panels.projected_due_ids);
    const studyQuery = panels.projected_due_ids.length ? "next_to_study_projected" : "next_to_study";
    expect(rows(studyQuery).slice(0, 5).map(r => [r.id, r.status])).toEqual(panels.study.map(r => [r.concept_id, r.status]));
    expect(rows("load_bearing").slice(0, 20).map(r => r.id)).toEqual(panels.warnings.map(r => r.concept_id));
    expect(rows("list_answers").slice(0, 100).map(r => r.id)).toEqual(answers.answers.map(r => r.id));
    expect(rows("mastery_timeline").map(r => r.id)).toEqual(panels.history.map(r => r.id));

    for (const [sectionId, label, status] of [
      ["map-h", "Show worth-rechecking queries", "slipped"],
      ["today-h", "Show due queries", "due"]
    ] as const) {
      const disclosure = page.locator(`section[aria-labelledby="${sectionId}"]`).getByText(label, { exact: true }).locator("..");
      const command = await disclosure.getByRole("heading", { name: "read_concept", exact: true })
        .locator("+ pre code").innerText();
      const expected = concepts.concepts.find(row => row.status === status);
      expect(expected).toBeDefined();
      expect(execute(command)[0].id).toBe(expected?.id);
    }
  } finally { rmSync(copy, { recursive: true, force: true }); }
});

test("the default view contains no internal words", async ({ page }) => {
  await page.goto(`${base}/students/ann`);
  await expect(page.getByTestId("today-sentence")).toBeVisible();
  await expectNoBannedTerms(page);
  await page.goto(`${base}/students/ann?concept=ratios`);
  await expect(page.getByRole("heading", { name: "Ratios", level: 2 })).toBeVisible();
  await expectNoBannedTerms(page);
  await page.goto(`${base}/students/graph-demo`);
  await expect(page.getByTestId("concept-fractions")).toBeVisible();
  await expectNoBannedTerms(page);
});

/**
 * Feeds one fake student through route interception with the same JSON shapes the API
 * returns (the demo server seeds ann and graph-demo only). The event stream never opens;
 * the page's first read still loads the snapshot. Names/prompts in these fixtures contain
 * none of the banned words, so the banned-list check is scoped to chrome, not user data.
 */
const mockStudent = async (
  page: Page,
  id: string,
  fx: { concepts: unknown; answers: unknown; panels: unknown; detail?: unknown }
) => {
  await page.route(`**/api/students/${id}/events`, async () => {
    await new Promise(() => {});
  });
  await page.route(`**/api/students/${id}/concepts/*`, (route) =>
    route.fulfill({ json: fx.detail ?? { code: "not_found", error: "no concept" } })
  );
  await page.route(`**/api/students/${id}/concepts`, (route) => route.fulfill({ json: fx.concepts }));
  await page.route(`**/api/students/${id}/answers*`, (route) => route.fulfill({ json: fx.answers }));
  await page.route(`**/api/students/${id}/panels*`, (route) => route.fulfill({ json: fx.panels }));
};

const emptyPanels = {
  at: "2026-12-01T10:00:00Z",
  projected_due_ids: [] as string[],
  queries: {},
  timezone: "UTC",
  checklists: [] as unknown[],
  study: [] as unknown[],
  risk: [] as unknown[],
  risk_ids: [] as string[],
  total_risk: 0,
  warnings: [] as unknown[],
  total_load_bearing: 0,
  due: [] as unknown[],
  total_due: 0,
  questions: [] as unknown[],
  history: [] as unknown[],
  why: null
};

/** A 27-topic, two-subject record (15 Alpha + 12 Beta) in layered chains (#72). */
const bigGraphFixture = () => {
  const baseNames = [
    "Fractions and decimals",
    "Plain language sentences",
    "Lists and tables",
    "Ratios and rates",
    "Percentages of amounts",
    "Reading scales carefully"
  ];
  const statuses = ["mastered", "practising", "not_started", "seen", "due", "slipped"];
  const layersBySubject: Record<string, number[]> = { alpha: [4, 5, 4, 2], beta: [4, 4, 4] };
  const concepts: { id: string; name: string; status: string; dependents: number; subject_id: string; subject_name: string }[] = [];
  const edges: { from: string; to: string }[] = [];
  for (const [subjectId, layers] of Object.entries(layersBySubject)) {
    const subjectName = subjectId === "alpha" ? "Alpha" : "Beta";
    layers.forEach((count, depth) => {
      for (let i = 0; i < count; i++) {
        const id = `${subjectId}${depth}-${i}`;
        concepts.push({
          id,
          name: baseNames[(depth * 3 + i) % baseNames.length],
          status: statuses[(depth * 2 + i) % statuses.length],
          dependents: depth === 0 ? 3 : 0,
          subject_id: subjectId,
          subject_name: subjectName
        });
        if (depth > 0) edges.push({ from: id, to: `${subjectId}${depth - 1}-${i % layers[depth - 1]}` });
      }
    });
  }
  return {
    concepts: { student: "big-map", concepts, edges },
    answers: { student: "big-map", total: 0, answers: [] },
    panels: {
      student: "big-map",
      ...emptyPanels,
      subjects: [
        { id: "alpha", name: "Alpha", concepts: 15, mastered: 0 },
        { id: "beta", name: "Beta", concepts: 12, mastered: 0 }
      ]
    }
  };
};

test("a student with no topics yet gets a sentence for every empty panel", async ({ page }) => {
  await mockStudent(page, "empty", {
    concepts: { student: "empty", concepts: [], edges: [] },
    answers: { student: "empty", total: 0, answers: [] },
    panels: { student: "empty", ...emptyPanels }
  });
  await page.goto(`${base}/students/empty`);
  await expect(page.getByTestId("today-sentence")).toContainText("there are no topics yet");
  await expect(page.getByText("Open your assistant and say Keystone review.", { exact: true })).toBeVisible();
  await expect(page.getByText(/No topics yet\. Topics appear here when your assistant adds a chapter\./)).toBeVisible();
  await expect(page.getByText(/Nothing is one step away yet\. It fills in as soon as/)).toBeVisible();
  await expect(page.getByText(/No map yet\. The map appears once topics/)).toBeVisible();
  await expect(page.getByText(/No answers yet\. Your answers will appear here/)).toBeVisible();
  await expect(page.getByText(/This fills in after a topic is mastered/)).toBeVisible();
  await expectNoBannedTerms(page);
});

test("a practising-only student shows the other groups' empty sentences and an empty detail", async ({ page }) => {
  const concept = { id: "plain", name: "Plain language sentences", status: "practising", dependents: 0 };
  await mockStudent(page, "one-topic", {
    concepts: { student: "one-topic", concepts: [concept], edges: [] },
    answers: { student: "one-topic", total: 0, answers: [] },
    panels: {
      student: "one-topic",
      ...emptyPanels,
      checklists: [
        {
          concept_id: "plain",
          distinct_days: { current: 1, required: 3, met: false },
          distinct_questions: { current: 2, required: 2, met: true },
          spread: { current_secs: 0, required_secs: 1209600, met: false },
          score: { current: 5, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: false, slips: 0 },
          cooldown: { in_cooldown: false, cooldown_until: null, required_hours: 48 }
        }
      ],
      study: [
        {
          concept_id: "plain",
          name: "Plain language sentences",
          status: "practising",
          explanation: "",
          rests_on_path: [],
          dependents: 0,
          evidence_count: 3,
          last_practiced_at: null,
          days_since_last_practice: null
        }
      ]
    },
    detail: {
      student: "one-topic",
      concept: {
        id: "plain",
        name: "Plain language sentences",
        description: "Short clear sentences.",
        status: "practising",
        dependents: 0,
        review_interval_days: 3,
        last_correct_at: null,
        mastered_at: null,
        slipped_at: null,
        prerequisites: [],
        required_by: [],
        questions: 0
      },
      history: [],
      prerequisites: [],
      dependents: []
    }
  });
  await page.goto(`${base}/students/one-topic`);
  await expect(page.getByTestId("today-plain")).toContainText("2 more days to master Plain language sentences");
  const row = page.getByTestId("concept-plain");
  await expect(row).toHaveAttribute("data-group", "practising");
  await expect(row).toContainText("Score 5/8 · Days 1/3 · Questions ✓");
  // The other three groups are empty in the browser, each with its when-it-fills sentence.
  await expect(page.getByText(/Topics with nothing left to master first will appear here\./)).toBeVisible();
  await expect(page.getByText(/Topics still waiting on an earlier topic will appear here\./)).toBeVisible();
  await expect(page.getByText(/Topics you have mastered will appear here\./)).toBeVisible();
  // Selecting the topic shows its detail empties.
  await row.getByRole("link", { name: "Plain language sentences" }).click();
  const detail = page.locator('section[aria-labelledby="detail-h"]');
  await expect(detail.getByText(/Nothing — this topic does not need anything first\./)).toBeVisible();
  await expect(detail.getByText(/Nothing needs this topic yet\. Topics that need it will appear here/)).toBeVisible();
  await expect(detail.getByText(/No changes yet\. Changes appear here after answers move this topic/)).toBeVisible();
  await expectNoBannedTerms(page);
});

test("a due blocker reads check-first in the row, the detail and what unlocks next", async ({ page }) => {
  const gates = {
    distinct_days: { current: 1, required: 3, met: false },
    distinct_questions: { current: 2, required: 2, met: true },
    spread: { current_secs: 0, required_secs: 1209600, met: false },
    score: { current: 5, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: false, slips: 0 },
    cooldown: { in_cooldown: false, cooldown_until: null, required_hours: 48 }
  };
  await mockStudent(page, "due-blocker", {
    concepts: {
      student: "due-blocker",
      concepts: [
        { id: "fractions", name: "Fractions", status: "due", dependents: 3 },
        { id: "plain", name: "Plain language sentences", status: "practising", dependents: 0 },
        { id: "lists", name: "Lists and tables", status: "not_started", dependents: 0 },
        { id: "tables", name: "Tables", status: "not_started", dependents: 0 },
        { id: "rates", name: "Rates", status: "mastered", dependents: 0 }
      ],
      edges: [
        { from: "plain", to: "fractions" },
        { from: "lists", to: "fractions" },
        { from: "tables", to: "fractions" },
        { from: "rates", to: "fractions" }
      ]
    },
    answers: { student: "due-blocker", total: 0, answers: [] },
    panels: {
      student: "due-blocker",
      ...emptyPanels,
      checklists: [{ concept_id: "plain", ...gates }],
      due: [{ concept_id: "fractions", name: "Fractions", due_at: "2026-12-01T09:00:00Z" }],
      total_due: 1,
      why: { concept_id: "plain", gates, blocking_chains: [["plain", "fractions"]] }
    },
    detail: {
      student: "due-blocker",
      concept: {
        id: "plain",
        name: "Plain language sentences",
        description: "Short clear sentences.",
        status: "practising",
        dependents: 0,
        review_interval_days: 3,
        last_correct_at: null,
        mastered_at: null,
        slipped_at: null,
        prerequisites: ["fractions"],
        required_by: [],
        questions: 0
      },
      history: [],
      prerequisites: [{ id: "fractions", name: "Fractions", status: "due", depth: 1, via: "plain" }],
      dependents: []
    }
  });
  await page.goto(`${base}/students/due-blocker?concept=plain`);
  const detail = page.locator('section[aria-labelledby="detail-h"]');
  await expect(detail.getByText(/Check Fractions first\./)).toBeVisible();
  await expect(detail).not.toContainText("Master Fractions first.");
  await expect(page.getByTestId("concept-plain")).toContainText("Check Fractions first.");
  // Mixed targets: unstarted ones are unlocked (with ", " between links), the started
  // one is finished.
  await expect(page.locator('section[aria-labelledby="unlocks-h"]')).toContainText(
    "Check Fractions, then you unlock Lists and tables, Tables and can finish Plain language sentences."
  );
  // The mastered Rates shares the missing set but is never an unlock target.
  await expect(page.locator('section[aria-labelledby="unlocks-h"]')).not.toContainText("Rates");
  await expectNoBannedTerms(page);
});

test("the subject switcher separates two subjects and remembers the choice", async ({ page }) => {
  const tagged = (id: string, name: string, subject_id: string) => ({
    id,
    name,
    status: "not_started",
    dependents: 0,
    subject_id,
    subject_name: subject_id === "alpha" ? "Alpha" : "Beta"
  });
  await mockStudent(page, "two-subjects", {
    concepts: {
      student: "two-subjects",
      concepts: [
        tagged("a1", "Alpha base", "alpha"),
        tagged("a2", "Alpha next", "alpha"),
        tagged("b1", "Beta base", "beta")
      ],
      edges: [{ from: "a2", to: "a1" }]
    },
    answers: {
      student: "two-subjects",
      total: 1,
      answers: [
        {
          id: "ans-b",
          seq: 1,
          concept_id: "b1",
          question_id: "q1",
          question_kind: "short_exact",
          verbatim: "x",
          correct: true,
          grader: "keystone",
          answered_at: "2026-12-01T09:00:00Z",
          day: "2026-12-01"
        }
      ]
    },
    panels: {
      student: "two-subjects",
      ...emptyPanels,
      subjects: [
        { id: "alpha", name: "Alpha", concepts: 2, mastered: 0 },
        { id: "beta", name: "Beta", concepts: 1, mastered: 0 }
      ],
      study: [
        { concept_id: "a1", name: "Alpha base", status: "not_started", explanation: "", rests_on_path: [], subject_id: "alpha", subject_name: "Alpha" },
        { concept_id: "b1", name: "Beta base", status: "not_started", explanation: "", rests_on_path: [], subject_id: "beta", subject_name: "Beta" }
      ]
    }
  });
  await page.goto(`${base}/students/two-subjects`);
  await expect(page.getByTestId("today-sentence")).toBeVisible();
  const switcher = page.getByTestId("subject-switcher");
  await expect(switcher).toBeVisible();
  await expect(switcher.locator("option")).toHaveText(["All subjects", "Alpha", "Beta"]);
  // All subjects (the default): both subjects' topics, today items and history.
  await expect(page.getByTestId("concept-a1")).toBeVisible();
  await expect(page.getByTestId("concept-b1")).toBeVisible();
  await expect(page.getByTestId("today-a1")).toBeVisible();
  await expectNoBannedTerms(page);

  // One subject: the other subject's topics, today items and answers are gone.
  await switcher.selectOption("beta");
  await expect(page.getByTestId("concept-b1")).toBeVisible();
  await expect(page.getByTestId("concept-a1")).toHaveCount(0);
  await expect(page.getByTestId("concept-a2")).toHaveCount(0);
  await expect(page.getByTestId("today-b1")).toBeVisible();
  await expect(page.getByTestId("today-a1")).toHaveCount(0);
  await expect(page.getByTestId("answer-ans-b")).toBeVisible();

  // The choice is remembered in this browser across a reload.
  await page.reload();
  await expect(page.getByTestId("subject-switcher")).toHaveValue("beta");
  await expect(page.getByTestId("concept-a1")).toHaveCount(0);

  // Back to All subjects restores everything.
  await page.getByTestId("subject-switcher").selectOption("");
  await expect(page.getByTestId("concept-a1")).toBeVisible();
  await expect(page.getByTestId("concept-b1")).toBeVisible();
});

test("hover and keyboard focus highlight direct neighbours; clicking a node opens it (#72)", async ({ page }) => {
  // Hover on the richer graph-demo graph (already slipped by the slip test above):
  // Fractions' direct dependents (Ratios, Decimals) stay lit, Rates (one step
  // further) and the Ratios->Rates edge dim.
  await page.goto(`${base}/students/graph-demo`);
  await expect(page.getByTestId("concept-fractions")).toContainText("Needs practice again");
  const isDim = (locator: ReturnType<typeof page.getByTestId>) =>
    locator.evaluate((el) => el.classList.contains("dim"));
  // Dependents thicken the outline for real now (inline stroke-width, #72 review):
  // Fractions (needed by other topics) computes thicker than Rates (needed by none).
  const computedStrokeWidth = (id: string) =>
    page
      .getByTestId(`graph-node-${id}`)
      .locator(".node-shape")
      .first()
      .evaluate((el) => parseFloat(getComputedStyle(el).strokeWidth));
  expect(await computedStrokeWidth("fractions")).toBeGreaterThan(await computedStrokeWidth("rates"));
  await page.getByTestId("graph-node-fractions").hover();
  await expect.poll(() => isDim(page.getByTestId("graph-node-ratios"))).toBe(false);
  await expect.poll(() => isDim(page.getByTestId("graph-node-decimals"))).toBe(false);
  await expect.poll(() => isDim(page.getByTestId("graph-node-rates"))).toBe(true);
  await expect
    .poll(() =>
      page.locator('path.edge[data-source="ratios"][data-target="rates"]').evaluate((el) => el.classList.contains("dim"))
    )
    .toBe(true);

  // Hover and focus are independent (#72 review): focusing Rates and then moving
  // the mouse away clears the hover highlight but Rates' focus highlight stays
  // (Fractions dims as a non-neighbour, Ratios stays lit), until blur clears it.
  await page.getByTestId("graph-node-rates").focus();
  await expect(page.getByTestId("graph-node-rates")).toBeFocused();
  await page.mouse.move(5, 5);
  await expect.poll(() => isDim(page.getByTestId("graph-node-fractions"))).toBe(true);
  await expect.poll(() => isDim(page.getByTestId("graph-node-ratios"))).toBe(false);
  await page.getByTestId("graph-node-rates").blur();
  await expect.poll(() => isDim(page.getByTestId("graph-node-fractions"))).toBe(false);

  // Keyboard on ann: focus follows the layers (Fractions, then Ratios), focus
  // highlights neighbours the same way, and Space activates the node like Enter.
  await page.goto(`${base}/students/ann`);
  await expect(page.getByTestId("today-sentence")).toBeVisible();
  const fractions = page.getByTestId("graph-node-fractions");
  const ratios = page.getByTestId("graph-node-ratios");
  await fractions.focus();
  await expect(fractions).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(ratios).toBeFocused();
  await expect.poll(() => isDim(fractions)).toBe(false);
  await ratios.press(" ");
  await expect(page).toHaveURL(/concept=ratios/);
  await expect(page.getByRole("heading", { name: "Ratios", level: 2 })).toBeVisible();

  // And a plain click on a node opens the same detail.
  await page.goto(`${base}/students/ann`);
  await expect(page.getByTestId("today-sentence")).toBeVisible();
  await page.getByTestId("graph-node-fractions").click();
  await expect(page).toHaveURL(/concept=fractions/);
});

test("a 27-topic two-subject map fits its box in All and in a single subject (#72)", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await mockStudent(page, "big-map", bigGraphFixture());
  await page.goto(`${base}/students/big-map`);
  await expect(page.getByTestId("today-sentence")).toBeVisible();
  const map = page.locator('section[aria-labelledby="map-h"]');
  // All subjects: one headed group per subject, every topic and arrow drawn, and
  // no vertical scrolling inside any map box at laptop width.
  await expect(map.locator('[data-testid^="graph-node-"]')).toHaveCount(27);
  await expect(map.locator("path.edge")).toHaveCount(19);
  await expect(map.locator("h3")).toHaveText(["Alpha", "Beta"]);
  const fits = () =>
    map.locator(".graph-scroll").evaluateAll((els) => els.every((el) => el.scrollHeight <= el.clientHeight));
  await expect.poll(fits).toBe(true);

  // One subject: a single unheaded group with only that subject's topics.
  await page.getByTestId("subject-switcher").selectOption("alpha");
  await expect(map.locator('[data-testid^="graph-node-"]')).toHaveCount(15);
  await expect(map.locator("h3")).toHaveCount(0);
  await expect(map.getByTestId("graph-node-beta0-0")).toHaveCount(0);
  await expect.poll(fits).toBe(true);
});

/**
 * Captures the topic map (the 27-topic two-subject mock above) under
 * `docs/media/topic-map/` (#72): dashboard light/dark at 1280px and 375px, plus
 * the alternative `dot` node style (via `?nodeStyle=dot`) at light 1280px.
 * Skipped unless TOPIC_MAP_SCREENSHOTS=1:
 * `TOPIC_MAP_SCREENSHOTS=1 npx playwright test e2e/dashboard.spec.ts -g "capture topic map dashboard"`.
 * The landing captures live in landing.spec.ts under the same gate.
 */
const topicMapShotsDir = fileURLToPath(new URL("../../docs/media/topic-map/", import.meta.url));

for (const scheme of ["light", "dark"] as const) {
  for (const width of [1280, 375]) {
    test(`capture topic map dashboard ${scheme}-${width}`, async ({ page }) => {
      test.skip(!process.env.TOPIC_MAP_SCREENSHOTS, "set TOPIC_MAP_SCREENSHOTS=1 to capture docs/media/topic-map");
      await page.setViewportSize({ width, height: 900 });
      await page.emulateMedia({ colorScheme: scheme });
      await mockStudent(page, "big-map", bigGraphFixture());
      await page.goto(`${base}/students/big-map`);
      await expect(page.getByTestId("today-sentence")).toBeVisible();
      const map = page.locator('section[aria-labelledby="map-h"]');
      await expect(map.locator("h3")).toHaveText(["Alpha", "Beta"]);
      mkdirSync(topicMapShotsDir, { recursive: true });
      await map.screenshot({ path: join(topicMapShotsDir, `dashboard-${scheme}-${width}.png`) });
    });
  }
}

test("capture topic map dashboard dot style light-1280", async ({ page }) => {
  test.skip(!process.env.TOPIC_MAP_SCREENSHOTS, "set TOPIC_MAP_SCREENSHOTS=1 to capture docs/media/topic-map");
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.emulateMedia({ colorScheme: "light" });
  await mockStudent(page, "big-map", bigGraphFixture());
  await page.goto(`${base}/students/big-map?nodeStyle=dot`);
  await expect(page.getByTestId("today-sentence")).toBeVisible();
  const map = page.locator('section[aria-labelledby="map-h"]');
  await expect(map.locator("h3")).toHaveText(["Alpha", "Beta"]);
  mkdirSync(topicMapShotsDir, { recursive: true });
  await map.screenshot({ path: join(topicMapShotsDir, "dashboard-dot-light-1280.png") });
});

test("the local home is unchanged and the header links to /help from the dashboard (#46)", async ({ page }) => {
  // Local (loopback, no sign-in) mode keeps today's behaviour at /: the student list, not
  // the landing page.
  await page.goto(`${base}/`);
  await expect(page.getByRole("heading", { name: "Students" })).toBeVisible();
  // Local mode has no operator concept (#74): /operator serves the same chooser.
  await page.goto(`${base}/operator`);
  await expect(page.getByRole("heading", { name: "Students" })).toBeVisible();
  await page.goto(`${base}/students/ann`);
  await expect(page.getByRole("heading", { name: "ann", level: 1 })).toBeVisible();
  await page.getByRole("link", { name: "Help" }).click();
  await expect(page).toHaveURL(/\/help$/);
  await expect(page.getByRole("heading", { name: "Help", level: 1 })).toBeVisible();
  await expect(
    page.getByText("Open your assistant and say Keystone review", { exact: true })
  ).toBeVisible();
});
