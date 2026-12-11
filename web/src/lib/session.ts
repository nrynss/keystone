/**
 * Who is looking at the page, as far as the public pages need to know.
 *
 * - `"in"`: public mode with a signed-in browser (`GET /auth/me` answers). The student
 *   dashboard and home behave exactly as before.
 * - `"out"`: public mode signed out (`/auth/me` answers 401). `/` shows the landing page
 *   instead of redirecting to sign-in.
 * - `"local"`: anything else — a loopback self-hosted server has no `/auth/me` (the SPA
 *   fallback answers with HTML, or the request fails). Local behaviour is unchanged: no
 *   sign-in, no landing page at `/`.
 */
export type SessionKind = "in" | "out" | "local";

export async function probeSession(signal?: AbortSignal): Promise<SessionKind> {
  try {
    const response = await fetch("/auth/me", {
      headers: { accept: "application/json" },
      signal
    });
    if (response.status === 401) return "out";
    if (!response.ok) return "local";
    const contentType = response.headers.get("content-type") ?? "";
    if (!contentType.includes("application/json")) return "local";
    const body: unknown = await response.json().catch(() => null);
    if (typeof body === "object" && body !== null && "student" in body) return "in";
    return "local";
  } catch {
    return "local";
  }
}

/** Real links used across the public pages (from README and docs; never invented). */
export const REPO_URL = "https://github.com/nrynss/keystone";
export const RELATE_URL = "https://relatedb.ai/docs/get-started/install/";
export const HACKATHON_URL = "https://relate.devpost.com/#requirements";
export const LICENSE_URL = `${REPO_URL}/blob/main/LICENSE`;
export const GRAPH_MODEL_URL = `${REPO_URL}/blob/main/docs/graph-model.md`;
export const MCP_DOC_URL = `${REPO_URL}/blob/main/docs/mcp.md`;
export const CLIENTS_DOC_URL = `${REPO_URL}/blob/main/docs/clients.md`;
