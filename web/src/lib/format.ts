/** "not_started" as "not started". */
export function statusLabel(status: string | null | undefined): string {
  return (status ?? "unknown").replaceAll("_", " ");
}

/** An ISO timestamp as local date and time, or the original text if it is not a date. */
export function when(iso: string | null | undefined): string {
  if (!iso) return "never";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

/** What an answer's `correct` flag means, in words. Null is an ungraded free-text answer. */
export function verdict(correct: boolean | null): "correct" | "incorrect" | "ungraded" {
  if (correct === null) return "ungraded";
  return correct ? "correct" : "incorrect";
}

/** How many concepts sit in each status, for the summary row. */
export function countByStatus(
  concepts: readonly { status: string }[]
): Record<string, number> {
  const counts: Record<string, number> = {};
  for (const c of concepts) counts[c.status] = (counts[c.status] ?? 0) + 1;
  return counts;
}

/**
 * What the page says when a student's data could not be read. `store_in_use` (HTTP 409) means
 * another Keystone process, an MCP session started by a chat client, holds this student's store;
 * the page's minute refresh recovers by itself once that session ends.
 */
export function failureText(failure: { code: string; message: string }, student: string): string {
  switch (failure.code) {
    case "not_found":
      return `No student called “${student}”.`;
    case "store_in_use":
      return "This student's store is open in another Keystone process; close that session or use its dashboard.";
    default:
      return `Could not load: ${failure.message}`;
  }
}
