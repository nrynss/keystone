/**
 * Who is looking at the page, as far as the public pages need to know.
 *
 * - `"in"`: public mode with a signed-in browser (`GET /auth/me` answers). `/` shows the
 *   landing page for them too, with a "My dashboard" link (#74).
 * - `"out"`: public mode signed out (`/auth/me` answers 401). `/` shows the landing page
 *   instead of redirecting to sign-in.
 * - `"local"`: anything else — a loopback self-hosted server has no `/auth/me` (the SPA
 *   fallback answers with HTML, or the request fails). Local behaviour is unchanged: no
 *   sign-in, no landing page at `/`.
 *
 * The probe also fetches `/auth/config` (`{github, email}`: which sign-in methods this
 * server actually has configured) so the public pages can word their sign-in claims to
 * match (#74). Any failure — including local mode, where the endpoint answers with the
 * SPA shell — defaults to GitHub shown and email hidden: never claim email sign-in when
 * unsure. The person's `name` comes from `/auth/me` (GitHub profile name, else login;
 * the address for an email account); it is a label to show them, never the internal id.
 * `/auth/me` carries `operator: true` only for the configured operator (#74) — absent for
 * everyone else, so a non-operator's answer is exactly the pre-feature shape.
 */
export type SessionKind = "in" | "out" | "local";

export interface AuthConfig {
  github: boolean;
  email: boolean;
}

/** The safe-side default: offer GitHub in the words, never claim email sign-in. */
export const DEFAULT_AUTH_CONFIG: AuthConfig = { github: true, email: false };

export interface SessionProbe {
  kind: SessionKind;
  /** The viewer's own student id when signed in (for links only; never shown as text). */
  student: string | null;
  /** The person's name to show them when signed in, else null. */
  name: string | null;
  /** The account login when signed in (the address for an email account), else null. */
  login: string | null;
  /** True only when `/auth/me` said this viewer is the configured operator (#74). */
  operator: boolean;
  config: AuthConfig;
}

/** The `/auth/me` operator flag: true only for the boolean `true` — a truthy string or
 * number is not the operator (#74). */
export function parseOperator(value: unknown): boolean {
  return value === true;
}

const str = (body: unknown, key: string): string | null => {
  if (typeof body !== "object" || body === null || !(key in body)) return null;
  const v = (body as Record<string, unknown>)[key];
  return typeof v === "string" && v.length > 0 ? v : null;
};

/** Which sign-in methods this server offers, from `GET /auth/config`; defaults on any doubt. */
export async function probeConfig(signal?: AbortSignal): Promise<AuthConfig> {
  try {
    const response = await fetch("/auth/config", {
      headers: { accept: "application/json" },
      signal
    });
    if (!response.ok) return DEFAULT_AUTH_CONFIG;
    const contentType = response.headers.get("content-type") ?? "";
    if (!contentType.includes("application/json")) return DEFAULT_AUTH_CONFIG;
    const body: unknown = await response.json().catch(() => null);
    if (typeof body !== "object" || body === null) return DEFAULT_AUTH_CONFIG;
    const { github, email } = body as Record<string, unknown>;
    return {
      github: typeof github === "boolean" ? github : DEFAULT_AUTH_CONFIG.github,
      email: typeof email === "boolean" ? email : DEFAULT_AUTH_CONFIG.email
    };
  } catch {
    return DEFAULT_AUTH_CONFIG;
  }
}

export async function probeSessionFull(signal?: AbortSignal): Promise<SessionProbe> {
  const configPromise = probeConfig(signal);
  let kind: SessionKind = "local";
  let student: string | null = null;
  let name: string | null = null;
  let login: string | null = null;
  let operator = false;
  try {
    const response = await fetch("/auth/me", {
      headers: { accept: "application/json" },
      signal
    });
    if (response.status === 401) {
      kind = "out";
    } else if (response.ok) {
      const contentType = response.headers.get("content-type") ?? "";
      if (contentType.includes("application/json")) {
        const body: unknown = await response.json().catch(() => null);
        student = str(body, "student");
        if (student !== null) {
          kind = "in";
          login = str(body, "login");
          // The server sends the effective name; fall back to the login, never the id.
          name = str(body, "name") ?? login;
          operator = parseOperator((body as Record<string, unknown>).operator);
        }
      }
    }
  } catch {
    // A failed probe is local mode, exactly as before.
  }
  return { kind, student, name, login, operator, config: await configPromise };
}

export async function probeSession(signal?: AbortSignal): Promise<SessionKind> {
  return (await probeSessionFull(signal)).kind;
}

/** Real links used across the public pages (from README and docs; never invented). */
export const REPO_URL = "https://github.com/nrynss/keystone";
export const RELATE_URL = "https://relatedb.ai/docs/get-started/install/";
export const HACKATHON_URL = "https://relate.devpost.com/#requirements";
export const LICENSE_URL = `${REPO_URL}/blob/main/LICENSE`;
export const GRAPH_MODEL_URL = `${REPO_URL}/blob/main/docs/graph-model.md`;
export const MCP_DOC_URL = `${REPO_URL}/blob/main/docs/mcp.md`;
export const CLIENTS_DOC_URL = `${REPO_URL}/blob/main/docs/clients.md`;
