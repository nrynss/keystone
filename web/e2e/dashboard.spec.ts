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
  await page.getByRole("heading", { name: "The map" }).locator("..").screenshot({ path: process.env.GRAPH_SCREENSHOT ?? testInfo.outputPath("concept-graph-slip.png") });
  await dependent.focus();
  await expect(dependent).toBeFocused();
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
  for (const theme of ["light", "dark"]) {
    await page.getByRole("button", { name: theme, exact: true }).click();
    await expect(page.getByTestId("graph-node-ratios")).toContainText("worth rechecking");
    await expect(page.getByTestId("graph-node-fractions")).toContainText("Needs practice again");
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

test("a student with no topics yet gets a sentence for every empty panel", async ({ page }) => {
  // The demo server seeds ann and graph-demo only, so the zero-topic state is fed through
  // route interception with the same JSON shapes the API returns (docs/dashboard.md). The
  // seeded demo names/prompts contain none of the banned words, so the banned-list check
  // below is scoped to chrome, not user data.
  await page.route("**/api/students/empty/events", async () => {
    await new Promise(() => {}); // never opens; the page's first read still loads the snapshot
  });
  await page.route("**/api/students/empty/concepts", (route) =>
    route.fulfill({ json: { student: "empty", concepts: [], edges: [] } })
  );
  await page.route("**/api/students/empty/answers*", (route) =>
    route.fulfill({ json: { student: "empty", total: 0, answers: [] } })
  );
  await page.route("**/api/students/empty/panels*", (route) =>
    route.fulfill({
      json: {
        student: "empty",
        at: "2026-12-01T10:00:00Z",
        projected_due_ids: [],
        queries: {},
        timezone: "UTC",
        checklists: [],
        study: [],
        risk: [],
        risk_ids: [],
        total_risk: 0,
        warnings: [],
        total_load_bearing: 0,
        due: [],
        total_due: 0,
        questions: [],
        history: [],
        why: null
      }
    })
  );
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
