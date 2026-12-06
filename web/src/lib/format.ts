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
