import { createApi, type ApiErrorParser } from "@nrynss/chaaya/api";
import type { AnswersResponse, ConceptDetail, ConceptsResponse, StudentsResponse } from "./types";

/**
 * Keystone's error body is `{"code": "not_found", "error": "no student `x`"}`. The parser maps it
 * onto Chaaya's `ApiError`, so a caller branches on `code` and may show `message`. Anything
 * else stays `http_error`.
 */
export const parseError: ApiErrorParser = (text) => {
  let body: unknown;
  try {
    body = JSON.parse(text);
  } catch {
    return undefined;
  }
  if (typeof body !== "object" || body === null) return undefined;
  const { code, error } = body as Record<string, unknown>;
  if (typeof code !== "string" || typeof error !== "string") return undefined;
  return { code, message: error };
};

const api = createApi({ parseError });

const REQUEST_TIMEOUT_MS = 10_000;

const seg = encodeURIComponent;

export function students(signal?: AbortSignal): Promise<StudentsResponse> {
  return api("/api/students", { signal, timeoutMs: REQUEST_TIMEOUT_MS });
}

export function concepts(student: string, signal?: AbortSignal): Promise<ConceptsResponse> {
  return api(`/api/students/${seg(student)}/concepts`, { signal, timeoutMs: REQUEST_TIMEOUT_MS });
}

export function concept(student: string, id: string, signal?: AbortSignal): Promise<ConceptDetail> {
  return api(`/api/students/${seg(student)}/concepts/${seg(id)}`, {
    signal,
    timeoutMs: REQUEST_TIMEOUT_MS
  });
}

export function answers(student: string, limit: number, signal?: AbortSignal): Promise<AnswersResponse> {
  return api(`/api/students/${seg(student)}/answers?limit=${limit}`, {
    signal,
    timeoutMs: REQUEST_TIMEOUT_MS
  });
}

/** The live stream's URL. Frames: `change` and `resync`; see src/dashboard/mod.rs. */
export function eventsUrl(student: string): string {
  return `/api/students/${seg(student)}/events`;
}

export function panels(student: string, selected: string | null, signal?: AbortSignal): Promise<import("./types").Panels> {
  const query = selected ? `?concept=${seg(selected)}` : "";
  return api(`/api/students/${seg(student)}/panels${query}`, { signal, timeoutMs: REQUEST_TIMEOUT_MS });
}
