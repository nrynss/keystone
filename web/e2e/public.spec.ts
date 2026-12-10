import { execFileSync, spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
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
