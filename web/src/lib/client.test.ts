import { ApiError } from "@nrynss/chaaya/api";
import { afterEach, describe, expect, it, vi } from "vitest";
import * as client from "./client";
import { json } from "./fixtures";

afterEach(() => vi.unstubAllGlobals());

describe("parseError", () => {
  const res = new Response();
  it("reads Keystone's error body", () => {
    expect(client.parseError(JSON.stringify({ code: "not_found", error: "no student `x`" }), res)).toEqual({
      code: "not_found",
      message: "no student `x`"
    });
  });
  it("leaves any other body to the generic code", () => {
    for (const body of ["", "nope", "[]", "null", '{"code":1,"error":"x"}', '{"message":"x"}']) {
      expect(client.parseError(body, res)).toBeUndefined();
    }
  });
});

describe("the api client", () => {
  it("throws a typed ApiError with our code and status", async () => {
    vi.stubGlobal("fetch", async () => json({ code: "bad_student_id", error: "invalid student id" }, 400));
    const err = await client.concepts("Bad").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect(err).toMatchObject({ code: "bad_student_id", status: 400, message: "invalid student id" });
  });

  it("keeps http_error for a body that is not ours", async () => {
    vi.stubGlobal("fetch", async () => new Response("<html>bad gateway</html>", { status: 502 }));
    expect(await client.students().catch((e: unknown) => e)).toMatchObject({ code: "http_error", status: 502 });
  });

  it("escapes ids in the path", async () => {
    const seen: string[] = [];
    vi.stubGlobal("fetch", async (input: RequestInfo | URL) => {
      seen.push(String(input));
      return json({});
    });
    await client.concept("ann", "a/b?c");
    await client.answers("ann", 5);
    expect(seen).toEqual(["/api/students/ann/concepts/a%2Fb%3Fc", "/api/students/ann/answers?limit=5"]);
  });
});
