import { execFileSync, spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { request as httpRequest, type IncomingHttpHeaders } from "node:http";
import { createServer, type Server } from "node:https";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium, expect, test, type Browser, type Page } from "@playwright/test";

// Keystone's own sign-in forms, submitted by a real Chromium against public mode
// (`examples/public_demo.rs`: host `keystone.test`, GitHub sign-in that signs in as `demo`).
//
// Chromium sends `Origin: null` for a form POST from a page whose referrer policy is
// `no-referrer`, even a same-origin one; Keystone's `Origin` check refused that, and the consent
// form failed in production with "cross-site form submission refused". These tests drive each
// form the way a person does, and check what the browser sent and that it was not refused.
//
// The test runs a TLS proxy with a throwaway self-signed certificate, as production has one in
// front: Chromium resolves `keystone.test`, `github.test` and `client.example` to it, so every
// page is `https://` (a secure origin: `__Host-` cookies are kept and `Sec-Fetch-*` headers are
// sent). The proxy forwards `keystone.test` to the demo's plain-HTTP port, answers GitHub's
// authorize page by sending the browser straight back with a code, and stands in for the
// OAuth client's redirect URI.

const demo = fileURLToPath(new URL("../../target/debug/examples/public_demo", import.meta.url));

let certDir: string;
let proxy: Server;
let server: ChildProcessWithoutNullStreams;
let browser: Browser;
let base: string; // https://keystone.test:PORT
let callback: string; // https://client.example:PORT/callback
let bounce: string; // https://client.example:PORT/bounce, which redirects on to app.example
let upstream: { host: string; port: number };

type Sent = { path: string; origin?: string; site?: string; status?: number };
/** Every POST the browser sent to Keystone: `Origin`, `Sec-Fetch-Site` and the status. */
let sent: Sent[] = [];
/** Serve Keystone's HTML as `no-referrer`, as before the fix. */
let noReferrer = false;

const one = (h: string | string[] | undefined) => (Array.isArray(h) ? h.join(",") : h);

function forward(req: import("node:http").IncomingMessage, res: import("node:http").ServerResponse) {
  const entry: Sent | undefined =
    req.method === "POST" ? { path: req.url ?? "", origin: one(req.headers.origin), site: one(req.headers["sec-fetch-site"]) } : undefined;
  if (entry) sent.push(entry);
  const up = httpRequest({ ...upstream, path: req.url, method: req.method, headers: req.headers }, (r) => {
    const headers: IncomingHttpHeaders = { ...r.headers };
    if (noReferrer && (headers["content-type"] ?? "").startsWith("text/html")) headers["referrer-policy"] = "no-referrer";
    if (entry) entry.status = r.statusCode;
    res.writeHead(r.statusCode ?? 502, headers);
    r.pipe(res);
  });
  up.on("error", () => res.writeHead(502).end());
  req.pipe(up);
}

test.beforeAll(async () => {
  certDir = mkdtempSync(join(tmpdir(), "keystone-e2e-"));
  const key = join(certDir, "key.pem");
  const cert = join(certDir, "cert.pem");
  execFileSync("openssl", [
    "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "1",
    "-keyout", key, "-out", cert, "-subj", "/CN=keystone.test",
    "-addext", "subjectAltName=DNS:keystone.test,DNS:github.test,DNS:client.example,DNS:app.example"
  ], { stdio: "ignore" });

  proxy = createServer({ key: readFileSync(key), cert: readFileSync(cert) }, (req, res) => {
    const host = (req.headers.host ?? "").split(":")[0];
    const url = new URL(req.url ?? "/", `https://${req.headers.host}`);
    if (host === "github.test") {
      // GitHub's authorize page, minus the page: straight back with a code (the demo's fake
      // token endpoint takes any code).
      const back = new URL(url.searchParams.get("redirect_uri") ?? "");
      back.search = new URLSearchParams({ code: "demo-code", state: url.searchParams.get("state") ?? "" }).toString();
      res.writeHead(302, { location: back.toString() }).end();
    } else if (host === "client.example" && url.pathname === "/bounce") {
      // Google's callback (oauth-redirect.googleusercontent.com) takes the code, then sends the
      // browser on to another origin: a second redirect the consent form did not name.
      res.writeHead(302, { location: `https://app.example:${req.headers.host?.split(":")[1]}/landing` }).end();
    } else if (host === "app.example") {
      res.writeHead(200, { "content-type": "text/html" }).end("<!doctype html><title>app</title><p>landed at the app</p>");
    } else if (host === "client.example") {
      res.writeHead(200, { "content-type": "text/html" }).end("<!doctype html><title>client</title><p>back at the client</p>");
    } else {
      forward(req, res);
    }
  });
  await new Promise<void>((resolve) => proxy.listen(0, "127.0.0.1", resolve));
  const port = (proxy.address() as AddressInfo).port;
  callback = `https://client.example:${port}/callback`;
  bounce = `https://client.example:${port}/bounce`;

  // Bounded by `timeout` so the server dies whatever happens to this process.
  server = spawn("timeout", ["120", demo, String(port)]);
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
    args: ["--host-resolver-rules=MAP keystone.test 127.0.0.1, MAP github.test 127.0.0.1, MAP client.example 127.0.0.1, MAP app.example 127.0.0.1"]
  });
});

test.afterAll(async () => {
  await browser?.close();
  server?.stdin.end(); // the demo shuts down when stdin closes; `timeout` reaps the rest
  proxy?.close();
  if (certDir) rmSync(certDir, { recursive: true, force: true });
});

test.beforeEach(() => {
  sent = [];
  noReferrer = false;
});

test("the auth page mobile navigation supports Enter, Escape, focus return and link selection", async () => {
  const page = await newPage();
  await page.setViewportSize({ width: 375, height: 812 });
  await page.goto(`${base}/auth/logout`);
  const menu = page.getByRole("button", { name: "Menu" });
  await menu.focus();
  await page.keyboard.press("Enter");
  await expect(menu).toHaveAttribute("aria-expanded", "true");
  await expect(page.getByRole("navigation", { name: "Main" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(menu).toHaveAttribute("aria-expanded", "false");
  await expect(menu).toBeFocused();
  await page.keyboard.press("Enter");
  await page.getByRole("link", { name: "Built on Relate" }).click();
  await expect(page).toHaveURL(/\/relate$/);
  await page.context().close();
});

test("the desktop auth header keeps its public navigation visible", async () => {
  const page = await newPage();
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto(`${base}/auth/logout`);
  await expect(page.getByRole("link", { name: "Built on Relate" })).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Main" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Menu" })).toBeHidden();
  await page.context().close();
});

async function newPage(): Promise<Page> {
  const context = await browser.newContext({ ignoreHTTPSErrors: true });
  return context.newPage();
}

/** A JSON POST from Node (not the browser) straight to the demo, as `keystone.test`. */
const postJson = (path: string, body: unknown) =>
  new Promise<{ status: number; json: Record<string, unknown> }>((resolve, reject) => {
    const data = JSON.stringify(body);
    const req = httpRequest(
      {
        ...upstream,
        path,
        method: "POST",
        headers: { host: new URL(base).host, "content-type": "application/json", "content-length": Buffer.byteLength(data) }
      },
      (res) => {
        let text = "";
        res.on("data", (c: Buffer) => (text += c.toString()));
        res.on("end", () => resolve({ status: res.statusCode ?? 0, json: JSON.parse(text) }));
      }
    );
    req.on("error", reject);
    req.end(data);
  });

const b64url = (b: Buffer) => b.toString("base64url");

/** A registered client's authorization URL (PKCE S256), as claude.ai would send the browser. */
async function authorizeUrl(state: string, redirect = callback): Promise<string> {
  const reg = await postJson("/oauth/register", {
    redirect_uris: [redirect],
    client_name: "Playwright client",
    token_endpoint_auth_method: "none",
    grant_types: ["authorization_code", "refresh_token"],
    response_types: ["code"]
  });
  expect(reg.status).toBe(201);
  const challenge = b64url(createHash("sha256").update(b64url(randomBytes(32))).digest());
  const u = new URL(`${base}/oauth/authorize`);
  u.search = new URLSearchParams({
    response_type: "code",
    client_id: String(reg.json.client_id),
    redirect_uri: redirect,
    state,
    code_challenge: challenge,
    code_challenge_method: "S256",
    scope: "keystone",
    resource: `${base}/mcp`
  }).toString();
  return u.toString();
}

/** The choice page, *Continue with GitHub*, the consent page, *Allow*: back at the client. */
async function connect(page: Page, state: string) {
  const choice = await page.goto(await authorizeUrl(state));
  await page.getByRole("button", { name: "Continue with GitHub" }).click();
  await page.getByRole("button", { name: "Allow" }).click();
  await page.waitForURL((u) => u.href.startsWith(`${callback}?`));
  const back = new URL(page.url());
  expect(back.searchParams.get("state")).toBe(state);
  expect(back.searchParams.get("code")).toBeTruthy();
  await expect(page.getByText("back at the client")).toBeVisible();
  return choice;
}

test("claude.ai's flow: the choice page, GitHub and the consent form reach the client with a code", async () => {
  const page = await newPage();
  const choice = await connect(page, "mcp-state");
  expect(choice?.headers()["referrer-policy"]).toBe("same-origin");
  // With the pages `same-origin`, both forms carry the real origin.
  expect(sent).toEqual([
    { path: "/auth/github", origin: base, site: "same-origin", status: 302 },
    { path: "/oauth/consent", origin: base, site: "same-origin", status: 200 }
  ]);
});

test("Gemini's flow: a client callback that redirects to another origin still lands", async () => {
  const page = await newPage();
  await page.goto(await authorizeUrl("gemini-state", bounce));
  await page.getByRole("button", { name: "Continue with GitHub" }).click();
  await page.getByRole("button", { name: "Allow" }).click();
  // Before the fix, Chromium applied the consent page's form-action to the whole redirect
  // chain and refused the hop to app.example: the page stayed on the consent form.
  await expect(page.getByText("landed at the app")).toBeVisible();
  expect(sent.filter((s) => s.path === "/oauth/consent").map((s) => s.status)).toEqual([200]);
});

test("from no-referrer pages, Chromium's Origin: null forms are still accepted", async () => {
  noReferrer = true;
  const page = await newPage();
  const choice = await connect(page, "null-state");
  expect(choice?.headers()["referrer-policy"]).toBe("no-referrer");
  // The production request: `null`, which the browser marks same-origin.
  expect(sent).toEqual([
    { path: "/auth/github", origin: "null", site: "same-origin", status: 302 },
    { path: "/oauth/consent", origin: "null", site: "same-origin", status: 200 }
  ]);
});

test("the dashboard signs in through the choice page and signs out through its form", async () => {
  const page = await newPage();
  await page.goto(`${base}/auth/login`);
  const dashboard = page.waitForResponse((r) => r.url() === `${base}/` && r.request().resourceType() === "document");
  await page.getByRole("button", { name: "Continue with GitHub" }).click();
  expect((await dashboard).headers()["referrer-policy"]).toBe("same-origin");

  const logout = await page.goto(`${base}/auth/logout`);
  expect(logout?.headers()["referrer-policy"]).toBe("same-origin");
  await expect(page.getByText("You are signed in as @demo")).toBeVisible();
  await page.getByRole("button", { name: "Sign out" }).click();
  await expect(page.getByRole("heading", { name: "Signed out" })).toBeVisible();

  expect(sent).toEqual([
    { path: "/auth/github", origin: base, site: "same-origin", status: 302 },
    { path: "/auth/logout", origin: base, site: "same-origin", status: 200 }
  ]);
});

test("signed in, / is the landing page with the person's name and My dashboard (#74)", async () => {
  const page = await newPage();
  await page.goto(`${base}/auth/login`);
  await page.getByRole("button", { name: "Continue with GitHub" }).click();

  // The landing page for a signed-in person too, and no Students list anywhere on it.
  await expect(
    page.getByRole("heading", { name: "Your study guide, inside the AI you already use." })
  ).toBeVisible();
  await expect(page.getByRole("heading", { name: "Students" })).toHaveCount(0);

  // The header shows the person's GitHub profile name and their own dashboard link; the
  // internal id is in the href only, never in visible text.
  await expect(page.locator("header .who")).toHaveText("Demo Student");
  const mine = page.getByRole("link", { name: /My dashboard/ }).first();
  await expect(mine).toBeVisible();
  await expect(mine).toHaveAttribute("href", "/students/gh-1");
  expect(await page.locator("body").innerText()).not.toContain("gh-1");
  // Every landing call to action (hero, dashboard section, final) is "My dashboard" too.
  for (const link of await page.getByRole("link", { name: /My dashboard/ }).all()) {
    await expect(link).toHaveAttribute("href", "/students/gh-1");
  }
  await expect(page.getByText("Sign in to your dashboard")).toHaveCount(0);

  // The dashboard heading and title are the person's name too.
  await mine.click();
  await expect(page.getByRole("heading", { name: "Demo Student", level: 1 })).toBeVisible();
  await expect(page).toHaveTitle(/Demo Student · Keystone/);
  await expect(page.getByTestId("today-sentence")).toBeVisible();
  expect(await page.locator("body").innerText()).not.toContain("gh-1");

  // The demo user is the operator: /operator lists the students.
  await page.goto(`${base}/operator`);
  await expect(page.getByRole("heading", { name: "Students" })).toBeVisible();
  await expect(page.getByRole("link", { name: "gh-1" })).toBeVisible();
});

test("signed in without the operator field, /operator shows the generic 404 view (#74)", async () => {
  const page = await newPage();
  // Sign in for real: on this harness the demo user is the operator, and its /auth/me
  // carries `operator: true` (the test above). Strike that one field by intercepting
  // /auth/me, which is exactly the answer a non-operator gets — the HTTP-layer
  // indistinguishability of /operator itself is covered by the Rust integration tests;
  // this checks the client-side rendering given such an answer, honestly labelled.
  await page.goto(`${base}/auth/login`);
  await page.getByRole("button", { name: "Continue with GitHub" }).click();
  await expect(
    page.getByRole("heading", { name: "Your study guide, inside the AI you already use." })
  ).toBeVisible();
  // (route.fetch cannot resolve keystone.test outside the browser, so the non-operator
  // answer is synthesised in exactly the pre-feature shape.)
  await page.route("**/auth/me", (route) =>
    route.fulfill({
      contentType: "application/json",
      body: JSON.stringify({
        student: "gh-1",
        name: "Demo Student",
        login: "demo",
        csrf: "intercepted"
      })
    })
  );

  await page.goto(`${base}/definitely-not-a-route`);
  await expect(page.getByRole("heading", { name: "404" })).toBeVisible();
  const unknownText = await page.locator("main").innerText();

  await page.goto(`${base}/operator`);
  await expect(page.getByRole("heading", { name: "404" })).toBeVisible();
  expect(await page.locator("main").innerText()).toBe(unknownText);
  await expect(page.getByRole("heading", { name: "Students" })).toHaveCount(0);
  await expect(page.getByRole("link", { name: "gh-1" })).toHaveCount(0);
});

test("signed out, /operator is the same 404 as an unknown path (#74)", async () => {
  const page = await newPage();
  const unknown = await page.goto(`${base}/definitely-not-here`);
  expect(unknown?.status()).toBe(404);
  const unknownBody = await unknown!.text();
  for (const path of ["/operator", "/operator/"]) {
    const res = await page.goto(`${base}${path}`);
    expect(res?.status(), path).toBe(404);
    expect(await res!.text(), path).toBe(unknownBody);
  }
});

// ---------------------------------------------------------------------------
// The styled pages (#52): axe in both themes, no request leaving the server's
// own origin, and (only when asked) the screenshots under docs/media/signin/.
// The pages follow the browser's colour scheme and load nothing external: their
// style, script and brand mark are inline, which axe is injected past with
// `bypassCSP`, as in dashboard.spec.ts.
// ---------------------------------------------------------------------------

const axeSource = readFileSync(fileURLToPath(new URL("../node_modules/axe-core/axe.min.js", import.meta.url)), "utf8");

async function themedPage(scheme: "light" | "dark", width?: number): Promise<Page> {
  const context = await browser.newContext({
    ignoreHTTPSErrors: true,
    colorScheme: scheme,
    bypassCSP: true,
    ...(width ? { viewport: { width, height: 900 } } : {})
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

for (const scheme of ["light", "dark"] as const) {
  test(`axe finds no serious violation on the choice and consent pages (${scheme})`, async () => {
    const page = await themedPage(scheme);
    await page.goto(await authorizeUrl(`axe-${scheme}`));
    await expect(page.getByRole("button", { name: "Continue with GitHub" })).toBeVisible();
    await expectNoSeriousAxe(page);
    await page.getByRole("button", { name: "Continue with GitHub" }).click();
    await expect(page.getByRole("button", { name: "Allow" })).toBeVisible();
    await expectNoSeriousAxe(page);
  });
}

test("the choice and consent pages request nothing from another host", async () => {
  const page = await newPage();
  const requested: string[] = [];
  page.on("request", (r) => requested.push(new URL(r.url()).host));
  const onlyBase = () => {
    expect(requested.length).toBeGreaterThan(0);
    expect([...new Set(requested)]).toEqual([new URL(base).host]);
  };
  await page.goto(await authorizeUrl("local-state"));
  await expect(page.getByRole("button", { name: "Continue with GitHub" })).toBeVisible();
  onlyBase();
  await page.getByRole("button", { name: "Continue with GitHub" }).click();
  await expect(page.getByRole("button", { name: "Allow" })).toBeVisible();
  // The GitHub leg is the one deliberate trip off-origin; reloading the consent
  // page now (its callback again) shows the same page, and the reload is what
  // this second check watches.
  requested.length = 0;
  await page.reload();
  await expect(page.getByRole("button", { name: "Allow" })).toBeVisible();
  onlyBase();
});

/**
 * Captures every sign-in page this harness can reach, in both themes at 1280px
 * and 375px, under `docs/media/signin/` (#52). Skipped unless SIGNIN_SCREENSHOTS=1.
 * One combination per invocation, because the demo server lives 120s:
 * `SIGNIN_SCREENSHOTS=1 npx playwright test e2e/public.spec.ts -g "capture sign-in pages light-1280"`.
 * `not_allowed` is not reachable here (the shared demo has no allowlist, so
 * nobody is refused; its captures were driven through a temporary
 * refusal-configured copy of the demo — see docs/media/signin/README.md), and
 * `too-many` has its own tests, asking for emailed codes until
 * the per-network send limit answers with that page, since an early burst
 * would refuse the flows the other pages need. The client's callback is held for a few seconds so the
 * continue page (an instant refresh away) can be photographed.
 */
const shotsDir = fileURLToPath(new URL("../../docs/media/signin/", import.meta.url));

const pace = () => new Promise((r) => setTimeout(r, 750));
const shot = (page: Page, name: string) => page.screenshot({ path: join(shotsDir, name), fullPage: true });

async function captureCombo(scheme: "light" | "dark", width: number) {
  mkdirSync(shotsDir, { recursive: true });
  const page = await themedPage(scheme, width);
  const tag = `${scheme}-${width}`;

      await page.goto(await authorizeUrl(`shots-${scheme}-${width}-a`));
      await expect(page.getByRole("button", { name: "Continue with GitHub" })).toBeVisible();
      await shot(page, `choose-${tag}.png`);
      await page.getByLabel("Your email address").fill("student@keystone.test");
      await page.getByRole("button", { name: "Email me a code" }).click();
      await expect(page.getByRole("heading", { name: "Check your email" })).toBeVisible();
      await shot(page, `code-entry-${tag}.png`);
      await pace();

      await page.goto(await authorizeUrl(`shots-${scheme}-${width}-b`));
      await page.getByRole("button", { name: "Continue with GitHub" }).click();
      await expect(page.getByRole("button", { name: "Allow" })).toBeVisible();
      await shot(page, `consent-${tag}.png`);
      // Hold the client's callback: the continue page refreshes on at once, so
      // it is photographed (not waited for) while its refresh is still pending.
      await page.route(/client\.example/, async (route) => {
        await new Promise((r) => setTimeout(r, 5000));
        await route.continue().catch(() => {});
      });
      await page.getByRole("button", { name: "Allow" }).click();
      await page.waitForTimeout(750);
      // A CDP shot, not a Playwright one: Playwright's screenshot waits for
      // the held navigation to settle and would photograph the client, not
      // this page, while CDP captures the surface that is actually on show.
      const cdp = await page.context().newCDPSession(page);
      const { data } = await cdp.send("Page.captureScreenshot", { format: "png" });
      await cdp.detach();
      writeFileSync(join(shotsDir, `continue-to-${tag}.png`), Buffer.from(data, "base64"));
      await pace();

      await page.goto(`${base}/oauth/authorize`);
      await expect(page.getByRole("heading", { name: "Keystone could not sign you in" })).toBeVisible();
      await shot(page, `error-${tag}.png`);
      await pace();

      await page.goto(`${base}/auth/login`);
      await page.getByRole("button", { name: "Continue with GitHub" }).click();
      await page.goto(`${base}/auth/logout`);
      await expect(page.getByRole("heading", { name: "Sign out of Keystone" })).toBeVisible();
      await shot(page, `logout-${tag}.png`);
      await page.getByRole("button", { name: "Sign out" }).click();
      await expect(page.getByRole("heading", { name: "Signed out" })).toBeVisible();
      await shot(page, `signed-out-${tag}.png`);
  await page.context().close();
}

async function captureTooMany(scheme: "light" | "dark", width: number) {
  mkdirSync(shotsDir, { recursive: true });
  const page = await themedPage(scheme, width);
  // The 429 page is the email send limit's (`too many sign-in codes from your
  // network`): ask for codes, in fresh flows once a flow's own sends are spent,
  // until the per-network limit answers. The middleware's flow-limit 429 is
  // JSON, not this page.
  for (let flow = 0; flow < 8; flow++) {
    await page.goto(`${base}/auth/login`);
    await page.getByLabel("Your email address").fill("student@keystone.test");
    await page.getByRole("button", { name: "Email me a code" }).click();
    await page.waitForTimeout(400);
    if (await page.getByText(/try again in/).isVisible().catch(() => false)) break;
    for (let send = 0; send < 3; send++) {
      await expect(page.getByRole("heading", { name: "Check your email" })).toBeVisible();
      await page.getByRole("button", { name: "Send a new code" }).click();
      await page.waitForTimeout(400);
      if (await page.getByText(/try again in/).isVisible().catch(() => false)) break;
    }
    if (await page.getByText(/try again in/).isVisible().catch(() => false)) break;
  }
  await expect(page.getByText(/try again in/)).toBeVisible();
  await shot(page, `too-many-${scheme}-${width}.png`);
  await page.context().close();
}

for (const scheme of ["light", "dark"] as const) {
  for (const width of [1280, 375]) {
    test(`capture sign-in pages ${scheme}-${width}`, async ({}, testInfo) => {
      testInfo.setTimeout(180_000);
      test.skip(!process.env.SIGNIN_SCREENSHOTS, "set SIGNIN_SCREENSHOTS=1 to capture docs/media/signin");
      await captureCombo(scheme, width);
    });
    test(`capture too-many ${scheme}-${width}`, async ({}, testInfo) => {
      testInfo.setTimeout(180_000);
      test.skip(!process.env.SIGNIN_SCREENSHOTS, "set SIGNIN_SCREENSHOTS=1 to capture docs/media/signin");
      await captureTooMany(scheme, width);
    });
  }
}

// Keep this last: deleting the shared fake identity changes the demo's state.
test("a signed-in student confirms account deletion from their dashboard", async () => {
  const page = await newPage();
  const login = await page.goto(`${base}/auth/login`);
  expect(login?.status()).toBe(200);
  await page.getByRole("button", { name: "Continue with GitHub" }).click();
  await page.getByRole("link", { name: /My dashboard/ }).first().click();
  const deletion = page.getByRole("link", { name: "Delete my account" });
  await expect(deletion).toHaveAttribute("href", "/auth/account/delete");
  await deletion.click();
  await expect(page.getByRole("heading", { name: "Delete my account" })).toBeVisible();
  await page.getByLabel("Name or email").fill("Demo Student");
  await page.getByRole("button", { name: "Delete my account" }).click();
  await expect(page.getByRole("heading", { name: "Account deleted" })).toBeVisible();
  expect(sent.filter((s) => s.path === "/auth/account/delete")).toEqual([
    { path: "/auth/account/delete", origin: base, site: "same-origin", status: 200 }
  ]);
  const me = await page.goto(`${base}/auth/me`);
  expect(me?.status()).toBe(401);
  await page.context().close();
});
