import { afterEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_AUTH_CONFIG, parseOperator, probeConfig, probeSessionFull } from "./session";

afterEach(() => vi.unstubAllGlobals());

const stubFetch = (me: () => Response, config: () => Response) =>
  vi.stubGlobal("fetch", async (input: RequestInfo | URL) =>
    String(input).includes("/auth/config") ? config() : me()
  );

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" }
  });

describe("probeConfig", () => {
  it("reads which sign-in methods the server has configured", async () => {
    stubFetch(
      () => json({ code: "unauthenticated" }, 401),
      () => json({ github: true, email: true })
    );
    expect(await probeConfig()).toEqual({ github: true, email: true });
  });

  it("defaults to email hidden on any doubt (never claim email sign-in unsure)", async () => {
    // Local mode: the SPA shell answers instead of JSON.
    stubFetch(
      () => new Response("<html>shell</html>", { headers: { "content-type": "text/html" } }),
      () => new Response("<html>shell</html>", { headers: { "content-type": "text/html" } })
    );
    expect(await probeConfig()).toEqual(DEFAULT_AUTH_CONFIG);
    expect(DEFAULT_AUTH_CONFIG.email).toBe(false);
    // A network failure defaults the same way.
    vi.stubGlobal("fetch", async () => {
      throw new Error("offline");
    });
    expect(await probeConfig()).toEqual(DEFAULT_AUTH_CONFIG);
    // A malformed body defaults the same way.
    stubFetch(
      () => json({}, 401),
      () => json({ github: "yes" })
    );
    expect(await probeConfig()).toEqual({ github: true, email: false });
  });
});

describe("probeSessionFull", () => {
  it("carries the signed-in person's name and student from /auth/me", async () => {
    stubFetch(
      () => json({ student: "gh-1", name: "Demo Student", login: "demo", csrf: "x" }),
      () => json({ github: true, email: false })
    );
    const probe = await probeSessionFull();
    expect(probe.kind).toBe("in");
    expect(probe.student).toBe("gh-1");
    expect(probe.name).toBe("Demo Student");
    expect(probe.login).toBe("demo");
    expect(probe.operator).toBe(false);
    expect(probe.config).toEqual({ github: true, email: false });
  });

  it("reads the operator flag only when /auth/me carries it (#74)", async () => {
    stubFetch(
      () => json({ student: "gh-1", name: "Op", login: "op", csrf: "x", operator: true }),
      () => json({ github: true, email: false })
    );
    expect((await probeSessionFull()).operator).toBe(true);
  });

  it("rejects a truthy non-boolean operator flag", async () => {
    stubFetch(
      () => json({ student: "gh-1", name: "Op", login: "op", csrf: "x", operator: "true" }),
      () => json({ github: true, email: false })
    );
    expect((await probeSessionFull()).operator).toBe(false);
    expect(parseOperator(true)).toBe(true);
    expect(parseOperator("true")).toBe(false);
    expect(parseOperator(1)).toBe(false);
    expect(parseOperator(undefined)).toBe(false);
  });

  it("falls back to the login when /auth/me has no name, never to the internal id", async () => {
    stubFetch(
      () => json({ student: "gh-1", login: "demo", csrf: "x" }),
      () => json({ github: true, email: true })
    );
    const probe = await probeSessionFull();
    expect(probe.name).toBe("demo");
  });

  it("signed-out still probes the config, for the landing page's wording", async () => {
    stubFetch(
      () => json({ code: "unauthenticated", error: "sign in" }, 401),
      () => json({ github: false, email: true })
    );
    const probe = await probeSessionFull();
    expect(probe).toMatchObject({ kind: "out", student: null, name: null });
    expect(probe.config).toEqual({ github: false, email: true });
  });
});
