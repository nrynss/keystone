import type { Checklist, ConceptSummary, Edge, Status } from "./types";

/**
 * Plain student words for the dashboard. This module is the one glossary for the student
 * page: status words, topic groups, the assistant call to action and the developer-toggle
 * storage key live here so other student-facing surfaces (for example #56) reuse the same
 * words instead of inventing new ones. Internal names stay in the API and in attributes
 * (`data-status`, CSS classes); they are never shown as text.
 */

/** The shared call to action. #56 must reuse this exact wording; see docs/dashboard.md. */
export const ASSISTANT_CTA = "Open your assistant and say Keystone review";

/** localStorage key remembering the one developer toggle (off by default). */
export const DEV_DETAILS_KEY = "keystone-dashboard-dev-details";

/** localStorage key remembering the chosen subject (#59), per student. */
export function subjectStorageKey(student: string): string {
  return `keystone-dashboard-subject:${student}`;
}

/** Whether a stored developer-toggle value means on. Anything else (including absent) is off. */
export function parseDevFlag(value: string | null | undefined): boolean {
  return value === "1" || value === "true";
}

/** Student words for each stored status. `slipped` is "needs practice again"; `due` is a
 * mastered topic whose next check is due. */
export const PLAIN_STATUS: Record<Status, string> = {
  not_started: "Not started yet",
  seen: "Started",
  practising: "Practising",
  mastered: "Mastered",
  slipped: "Needs practice again",
  due: "Mastered, due for a check"
};

/** "not_started" as "Not started yet"; an unknown status falls back to spaced words. */
export function statusLabel(status: string | null | undefined): string {
  return PLAIN_STATUS[status as Status] ?? (status ?? "unknown").replaceAll("_", " ");
}

/** An ISO timestamp as local date and time, or the original text if it is not a date. */
export function when(iso: string | null | undefined): string {
  if (!iso) return "never";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

/** The calendar day (`yyyy-mm-dd`) of an instant in `timezone`, for comparing with the
 * store-local `day` an answer was recorded on. Falls back to the UTC date. */
export function localDay(iso: string, timezone?: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso.slice(0, 10);
  try {
    const parts = new Intl.DateTimeFormat("en-CA", {
      timeZone: timezone,
      year: "numeric",
      month: "2-digit",
      day: "2-digit"
    }).formatToParts(d);
    const get = (t: string) => parts.find((p) => p.type === t)?.value ?? "";
    return `${get("year")}-${get("month")}-${get("day")}`;
  } catch {
    return iso.slice(0, 10);
  }
}

/** A short local date for a note ("3 Dec 2026"), in the study timezone when given. */
export function dayLabel(iso: string | null | undefined, timezone?: string): string {
  if (!iso) return "";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso.slice(0, 10);
  try {
    return d.toLocaleDateString(undefined, { timeZone: timezone, day: "numeric", month: "short", year: "numeric" });
  } catch {
    return d.toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
  }
}

/**
 * The instant `days` calendar days after `iso` in `timezone`, at local noon that day — so a
 * daylight-saving change cannot shift the result onto the wrong date (adding 86,400,000 ms
 * can). Falls back to UTC for an unknown timezone. Approximate around the spring-forward gap
 * (local noon always exists, which is why noon is the anchor).
 */
export function addCalendarDays(iso: string, days: number, timezone?: string): string {
  const [y, mo, d] = localDay(iso, timezone).split("-").map(Number);
  const shifted = new Date(Date.UTC(y, mo - 1, d + days));
  const ty = shifted.getUTCFullYear(), tm = shifted.getUTCMonth() + 1, td = shifted.getUTCDate();
  const noonUtc = Date.UTC(ty, tm - 1, td, 12);
  const offsetMs = (atMs: number): number => {
    try {
      const parts = new Intl.DateTimeFormat("en-CA", {
        timeZone: timezone,
        year: "numeric", month: "2-digit", day: "2-digit",
        hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23"
      }).formatToParts(new Date(atMs));
      const get = (t: string) => Number(parts.find((p) => p.type === t)?.value ?? 0);
      return Date.UTC(get("year"), get("month") - 1, get("day"), get("hour"), get("minute"), get("second")) - Math.floor(atMs / 1000) * 1000;
    } catch {
      return 0;
    }
  };
  let guess = noonUtc;
  for (let i = 0; i < 3; i++) {
    const corrected = noonUtc - offsetMs(guess);
    if (corrected === guess) break;
    guess = corrected;
  }
  return new Date(guess).toISOString();
}

/** "A", "A and B", "A, B and C". */
export function joinNames(names: readonly string[]): string {
  if (names.length === 0) return "";
  if (names.length === 1) return names[0];
  if (names.length === 2) return `${names[0]} and ${names[1]}`;
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

function plural(n: number, one: string, many: string): string {
  return n === 1 ? one : many;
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
 * another Keystone window, an assistant session started by a chat client, holds this student's
 * data; the page's minute refresh recovers by itself once that session ends.
 */
export function failureText(failure: { code: string; message: string }, student: string): string {
  switch (failure.code) {
    case "not_found":
      return `No student called “${student}”.`;
    case "store_in_use":
      return "This student's page is open in another Keystone window; close that window, or use the dashboard from that window.";
    default:
      return `Could not load: ${failure.message}`;
  }
}

/** Direct prerequisites by dependent id, from the edges (`from` needs `to` first). */
export function directPrerequisites(
  concepts: readonly ConceptSummary[],
  edges: readonly Edge[]
): Map<string, string[]> {
  const known = new Set(concepts.map((c) => c.id));
  const out = new Map<string, string[]>(concepts.map((c) => [c.id, []]));
  for (const e of edges) {
    if (known.has(e.from) && known.has(e.to)) out.get(e.from)?.push(e.to);
  }
  for (const list of out.values()) list.sort();
  return out;
}

/**
 * Concepts a dependent can build on right now — the canonical study frontier rule
 * (`next_to_study`/`next_to_study_projected`): stored status exactly `mastered` and not
 * projected due at the snapshot (its review interval has elapsed, so it comes first as a
 * due check today rather than silently counting as done). Stored `due` likewise does not
 * count until checked again.
 */
export function frontierReadyIds(
  concepts: readonly ConceptSummary[],
  projectedDueIds: readonly string[] = []
): Set<string> {
  const projected = new Set(projectedDueIds);
  const out = new Set<string>();
  for (const c of concepts) if (c.status === "mastered" && !projected.has(c.id)) out.add(c.id);
  return out;
}

export type TopicGroup = "practising" | "ready" | "not-ready" | "mastered";

/** Student group labels, in page order. */
export const TOPIC_GROUPS: { id: TopicGroup; label: string; empty: string }[] = [
  {
    id: "practising",
    label: "Practising",
    empty: "Topics you have started practising will appear here."
  },
  {
    id: "ready",
    label: "Ready to start",
    empty: "Topics with nothing left to master first will appear here."
  },
  {
    id: "not-ready",
    label: "Not ready yet",
    empty: "Topics still waiting on an earlier topic will appear here."
  },
  {
    id: "mastered",
    label: "Mastered",
    empty: "Topics you have mastered will appear here."
  }
];

/**
 * Maps a stored status to a student group. `mastered` and `due` (mastered, review due) are
 * Mastered; `seen`, `practising` and `slipped` (needs practice again) are Practising — the
 * student has started them; a `not_started` topic is Ready to start when every topic it
 * needs first is mastered, otherwise Not ready yet.
 */
export function topicGroupOf(status: Status, ready: boolean): TopicGroup {
  switch (status) {
    case "mastered":
    case "due":
      return "mastered";
    case "seen":
    case "practising":
    case "slipped":
      return "practising";
    case "not_started":
      return ready ? "ready" : "not-ready";
    default:
      return ready ? "ready" : "not-ready";
  }
}

export interface TopicRow {
  concept: ConceptSummary;
  /** Direct prerequisites not frontier-ready, by name — what to do first. */
  missingNames: string[];
  /** The subset of those due for a check (stored due or projected due), by name. Partitioned
   * by id before naming, so a non-due topic sharing a due topic's name survives. */
  missingDueNames: string[];
  /** The rest, to master, by name (id-partitioned like `missingDueNames`). */
  missingMasterNames: string[];
}

export interface TopicSection {
  id: TopicGroup;
  label: string;
  empty: string;
  topics: TopicRow[];
}

/** The student's topics grouped for the page. Groups always appear in TOPIC_GROUPS order;
 * rows are sorted by topic name. With `subjectId` (#59) only that subject's topics are
 * grouped; omitted, every subject's are. */
export function groupTopics(
  concepts: readonly ConceptSummary[],
  edges: readonly Edge[],
  projectedDueIds: readonly string[] = [],
  subjectId?: string
): TopicSection[] {
  if (subjectId) concepts = concepts.filter((c) => c.subject_id === subjectId);
  const byId = new Map(concepts.map((c) => [c.id, c]));
  const done = frontierReadyIds(concepts, projectedDueIds);
  const projected = new Set(projectedDueIds);
  const prereqs = directPrerequisites(concepts, edges);
  const sections: TopicSection[] = TOPIC_GROUPS.map((g) => ({ ...g, topics: [] }));
  const sorted = [...concepts].sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id));
  for (const concept of sorted) {
    const missingIds = (prereqs.get(concept.id) ?? []).filter((id) => !done.has(id));
    const missing = missingIds.map((id) => byId.get(id)?.name ?? id);
    const isDue = (id: string) => byId.get(id)?.status === "due" || projected.has(id);
    const missingDueNames = missingIds.filter(isDue).map((id) => byId.get(id)?.name ?? id);
    const missingMasterNames = missingIds
      .filter((id) => !isDue(id))
      .map((id) => byId.get(id)?.name ?? id);
    const ready = missing.length === 0;
    const group = topicGroupOf(concept.status, ready);
    sections.find((s) => s.id === group)?.topics.push({ concept, missingNames: missing, missingDueNames, missingMasterNames });
  }
  return sections;
}

/** Checklists by concept id, from a panels response (absent on older responses). */
export function checklistById(checklists: readonly Checklist[] | undefined): Map<string, Checklist> {
  return new Map((checklists ?? []).map((c) => [c.concept_id, c]));
}

/**
 * The mastery checklist as plain progress: "Score 5/8 · Days 1/3 · Questions ✓".
 * A gate that is met (current >= required — it can overshoot, like score 11/8) shows a
 * tick instead of the numbers; below the required amount the numbers show progress.
 * A mastered (or review-due) topic appends "— complete". Empty when no checklist is known.
 */
export function formatChecklist(
  checklist: Checklist | undefined | null,
  status?: Status | string
): string {
  if (!checklist) return "";
  const gate = (label: string, current: number, required: number) =>
    current >= required ? `${label} ✓` : `${label} ${current}/${required}`;
  const text =
    `${gate("Score", checklist.score.current, checklist.score.required_mastered)}` +
    ` · ${gate("Days", checklist.distinct_days.current, checklist.distinct_days.required)}` +
    ` · ${gate("Questions", checklist.distinct_questions.current, checklist.distinct_questions.required)}`;
  return status === "mastered" || status === "due" ? `${text} — complete` : text;
}

export interface TopicNoteInput {
  status: Status | string;
  checklist?: Checklist | null;
  /** Names of direct prerequisites not frontier-ready (master or check first). */
  missingNames?: readonly string[];
  /** The subset of those due for a check first (stored or projected due). */
  missingDueNames?: readonly string[];
  /**
   * The rest, to master — partitioned by id by the caller when available (so a non-due
   * topic sharing a due topic's name is kept). When omitted, derived from `missingNames`
   * by name as a fallback for name-only callers.
   */
  missingMasterNames?: readonly string[];
  /**
   * Whether the student already has a correct Keystone-graded answer for this topic on
   * the snapshot day — the only kind that advances the distinct-day gate.
   */
  practisedToday?: boolean;
  /** Whether a check of this mastered topic is due today. */
  dueToday?: boolean;
  /** Names of earlier topics that need practice again (for a mastered topic). */
  recheckNames?: readonly string[];
  timezone?: string;
}

/**
 * The one next step for a topic row, in plain words, derived from its checklist: what is
 * still missing (days, spacing, score), whether it is resting, or when to come back.
 * At most one sentence per concern, in the order: check due prerequisites, master the
 * rest first, resting (which wins over spacing — a resting topic's next useful moment is
 * its rest end), come back tomorrow, answer today for the next day, spacing, then
 * review/recheck notes. Mastered/due topics short-circuit above: "Mastered." (plus the
 * due-check sentence when due, and any worth-rechecking note), never gate deficits.
 */
export function topicNotes(input: TopicNoteInput): string[] {
  const notes: string[] = [];
  const cl = input.checklist ?? undefined;
  // Mastered is sticky: a mastered topic can show a gate still unmet on paper (the
  // spacing requirement grows with the subject span), but it must never read as
  // not-yet-mastered. No gate-deficit notes here — only the due-check prompt, and the
  // worth-rechecking note (which is about an earlier topic, not this one's gates).
  if (input.status === "mastered" || input.status === "due") {
    notes.push(
      input.status === "due" || input.dueToday
        ? "Mastered. Due for a quick check today."
        : "Mastered."
    );
    if (input.recheckNames?.length) {
      notes.push(`Worth rechecking — ${joinNames(input.recheckNames)} needs practice again first.`);
    }
    return notes;
  }
  const dueNames = input.missingDueNames ?? [];
  if (dueNames.length) {
    notes.push(`Check ${joinNames(dueNames)} first.`);
  }
  const dueSet = new Set(dueNames);
  const masterMissing =
    input.missingMasterNames ??
    (input.missingNames ?? []).filter((n) => !dueSet.has(n));
  if (masterMissing.length) {
    notes.push(`Master ${joinNames(masterMissing)} first.`);
  }
  if (cl?.cooldown.in_cooldown && cl.cooldown.cooldown_until) {
    notes.push(`Resting until ${dayLabel(cl.cooldown.cooldown_until, input.timezone)}.`);
  } else if (cl && cl.distinct_days.current < cl.distinct_days.required) {
    if (input.practisedToday) {
      notes.push(
        `Come back tomorrow for day ${cl.distinct_days.current + 1} of ${cl.distinct_days.required}.`
      );
    } else if (input.status === "practising" || input.status === "seen" || input.status === "slipped") {
      notes.push(
        `Answer today for day ${cl.distinct_days.current + 1} of ${cl.distinct_days.required}.`
      );
    }
  }
  if (
    cl &&
    !cl.cooldown.in_cooldown &&
    !input.practisedToday &&
    !cl.spread.met &&
    cl.distinct_days.met &&
    cl.distinct_questions.met &&
    cl.score.mastered_met &&
    !(input.missingNames?.length)
  ) {
    const left = Math.ceil(Math.max(0, cl.spread.required_secs - cl.spread.current_secs) / 86_400);
    notes.push(`Needs ${left} more ${plural(left, "day", "days")} of spacing before it counts as mastered.`);
  }
  if (input.recheckNames?.length) {
    notes.push(`Worth rechecking — ${joinNames(input.recheckNames)} needs practice again first.`);
  }
  return notes;
}

export interface TodayItem {
  id: string;
  name: string;
  reason: string;
  kind: "due" | "study";
}

export interface TodayPlan {
  sentence: string;
  items: TodayItem[];
  /** ISO instant of the next useful day, when nothing is useful today; otherwise null. */
  nextDay: string | null;
}

export interface StudyLike {
  concept_id: string;
  name: string;
  status: Status | string;
  subject_id?: string | null;
}

/**
 * What to answer today. Due checks come first, then the ready-to-study frontier from the
 * panels snapshot, each with the reason its checklist gives (more days, more spacing,
 * points or questions still needed). A topic resting after needing practice again, or one
 * whose only remaining gates are time-based (distinct days, spacing) and which was already
 * practised today with a correct Keystone-graded answer — the only kind that advances
 * those gates — is not a today item; it sets the next useful day instead: tomorrow (the
 * earliest day another answer helps — mastery itself may need further days after that).
 * Pure: pass the snapshot time,
 * the study timezone and the answers (with their recorded days, correctness and grader) in.
 * The answers snapshot is the newest 100, so in a very long history today's answer could
 * be missed here; that only ever offers a topic a day early, never hides a due check.
 */
export function buildToday(input: {
  concepts: readonly ConceptSummary[];
  study: readonly StudyLike[];
  due: readonly { concept_id: string; name: string; subject_id?: string | null }[];
  checklists?: readonly Checklist[];
  answers?: readonly { concept_id: string; day: string; correct?: boolean | null; grader?: string }[];
  nowIso: string;
  timezone?: string;
  /** Only this subject's due checks and study items (#59); omitted, every subject's. */
  subjectId?: string;
}): TodayPlan {
  const tz = input.timezone;
  const today = localDay(input.nowIso, tz);
  const byId = checklistById(input.checklists);
  const selected = input.subjectId || undefined;
  const subjectOf = new Map(input.concepts.map((c) => [c.id, c.subject_id]));
  const inSubject = (conceptId: string, field?: string | null) =>
    !selected || (subjectOf.get(conceptId) ?? field) === selected;
  const scopedConcepts = selected
    ? input.concepts.filter((c) => c.subject_id === selected)
    : input.concepts;
  const practisedToday = (id: string) =>
    (input.answers ?? []).some(
      (a) => a.concept_id === id && a.day === today && a.correct === true && a.grader === "keystone"
    );

  const items: TodayItem[] = [];
  const seen = new Set<string>();
  for (const d of input.due) {
    if (seen.has(d.concept_id)) continue;
    if (!inSubject(d.concept_id, d.subject_id)) continue;
    seen.add(d.concept_id);
    items.push({ id: d.concept_id, name: d.name, reason: "Mastered earlier and due for a quick check today.", kind: "due" });
  }

  let nextDay: string | null = null;
  const waitUntil = (iso: string | null | undefined) => {
    if (iso && (!nextDay || iso < nextDay)) nextDay = iso;
  };

  for (const item of input.study) {
    if (seen.has(item.concept_id)) continue;
    if (!inSubject(item.concept_id, item.subject_id)) continue;
    // A mastered/due topic that somehow reaches the study list (e.g. past the due list's
    // cap) gets due-check wording, never a gate-deficit reason.
    if (item.status === "mastered" || item.status === "due") {
      seen.add(item.concept_id);
      items.push({ id: item.concept_id, name: item.name, reason: "Mastered earlier and due for a quick check today.", kind: "due" });
      continue;
    }
    const cl = byId.get(item.concept_id);
    if (cl?.cooldown.in_cooldown) {
      waitUntil(cl.cooldown.cooldown_until);
      continue;
    }
    const already = practisedToday(item.concept_id);
    let reason: string;
    if (!cl) {
      reason = "Ready to practise today.";
    } else {
      const daysLeft = cl.distinct_days.required - cl.distinct_days.current;
      const questionsLeft = cl.distinct_questions.required - cl.distinct_questions.current;
      const scoreLeft = cl.score.required_mastered - cl.score.current;
      const spreadLeftDays = cl.spread.met
        ? 0
        : Math.ceil(Math.max(0, cl.spread.required_secs - cl.spread.current_secs) / 86_400);
      if (already && (daysLeft > 0 || spreadLeftDays > 0) && questionsLeft <= 0 && scoreLeft <= 0) {
        // Another answer today cannot add a distinct day or more spacing, and every
        // answer-fixable gate is already met. Tomorrow is the next useful day: an answer
        // then advances both time-based gates (mastery may still need further days).
        waitUntil(addCalendarDays(input.nowIso, 1, tz));
        continue;
      }
      if (daysLeft > 0) {
        reason = `${daysLeft} more ${plural(daysLeft, "day", "days")} to master ${item.name}.`;
      } else if (!cl.spread.met) {
        reason = `${item.name} needs ${spreadLeftDays} more ${plural(spreadLeftDays, "day", "days")} of spacing to master.`;
      } else if (questionsLeft > 0) {
        reason = `${questionsLeft} more ${plural(questionsLeft, "question", "questions")} needed to master ${item.name}.`;
      } else if (scoreLeft > 0) {
        reason = `${scoreLeft} more ${plural(scoreLeft, "point", "points")} needed to master ${item.name}.`;
      } else {
        reason = `One more good answer should master ${item.name}.`;
      }
    }
    seen.add(item.concept_id);
    items.push({ id: item.concept_id, name: item.name, reason, kind: "study" });
  }

  if (items.length) {
    return {
      sentence: `You have ${items.length} ${plural(items.length, "topic", "topics")} to answer today.`,
      items,
      nextDay: null
    };
  }
  if (nextDay) {
    return { sentence: `Nothing useful to answer today. Come back on ${dayLabel(nextDay, tz)}.`, items, nextDay };
  }
  if (scopedConcepts.length === 0) {
    return { sentence: "Nothing to answer today — there are no topics yet.", items, nextDay: null };
  }
  if (scopedConcepts.every((c) => c.status === "mastered" || c.status === "due")) {
    return {
      sentence: "Nothing to answer today — everything here is mastered and nothing is due.",
      items,
      nextDay: null
    };
  }
  return {
    sentence: "Nothing useful to answer today — first master a topic marked “Not ready yet” below.",
    items,
    nextDay: null
  };
}

export interface UnlockGroup {
  /** Topics in the exact set that unlocks these, by name. */
  missingNames: string[];
  /** The subset due for a check first (stored or projected due), by name. */
  missingDueNames: string[];
  /** The rest, to master, by name. */
  missingMasterNames: string[];
  /** Topics those unlock, by name. */
  unlockNames: string[];
  unlockIds: string[];
  /** The same targets with ids and started-ness, for the unlock/finish wording. */
  targets: UnlockTarget[];
}

/**
 * Splits blocking prerequisites into due-for-a-check vs still-to-master, for the detail
 * panel's next step. A blocker is due when its stored status is `due` or it is projected
 * due at the snapshot — the same split the topic rows use, so both places word it alike.
 */
export function blockerSplit(
  blockers: readonly { id: string; name: string }[],
  concepts: readonly ConceptSummary[],
  projectedDueIds: readonly string[] = []
): { missingNames: string[]; missingDueNames: string[]; missingMasterNames: string[] } {
  const byId = new Map(concepts.map((c) => [c.id, c]));
  const projected = new Set(projectedDueIds);
  const missingNames: string[] = [];
  const missingDueNames: string[] = [];
  const missingMasterNames: string[] = [];
  for (const b of blockers) {
    const name = byId.get(b.id)?.name ?? b.name;
    missingNames.push(name);
    // Partition per blocker id: a non-due namesake must not be dropped by name.
    if (byId.get(b.id)?.status === "due" || projected.has(b.id)) missingDueNames.push(name);
    else missingMasterNames.push(name);
  }
  return { missingNames, missingDueNames, missingMasterNames };
}

/** One topic a set unlocks (or lets the student finish), with whether it was started. */
export interface UnlockTarget {
  id: string;
  name: string;
  /** Started = status is not `not_started` (seen/practising/slipped). Mastered/due topics
   * never reach this list — `unlocksNext` excludes them as targets. */
  started: boolean;
}

/**
 * The unlocks sentence, split for rendering: the lead (what to check/master, plus the
 * verb phrase) and the target lists. Targets not yet started are *unlocked*; targets
 * already started are *finished* once the set is dealt with — "… and you unlock X",
 * "…, then you can finish X", or mixed "…, then you unlock X and can finish Y".
 * With no targets the lead is just the check/master clause.
 */
export function unlockParts(
  missingDueNames: readonly string[],
  missingMasterNames: readonly string[],
  targets: readonly UnlockTarget[] = []
): { lead: string; unlockTargets: UnlockTarget[]; finishTargets: UnlockTarget[] } {
  const clauses: string[] = [];
  if (missingDueNames.length) clauses.push(`Check ${joinNames(missingDueNames)}`);
  if (missingMasterNames.length) {
    clauses.push(`${missingDueNames.length ? "master" : "Master"} ${joinNames(missingMasterNames)}`);
  }
  const missingLead = clauses.join(" and ");
  const unlockTargets = targets.filter((t) => !t.started);
  const finishTargets = targets.filter((t) => t.started);
  let lead = missingLead;
  if (unlockTargets.length && finishTargets.length) lead += ", then you unlock";
  else if (unlockTargets.length) lead += " and you unlock";
  else if (finishTargets.length) lead += ", then you can finish";
  return { lead, unlockTargets, finishTargets };
}

/**
 * The unlocks sentence as plain text, splitting the set by what each topic needs: due
 * ones are checked, the rest mastered — "Check A and master C", "Check X", "Master X".
 * Targets named here are treated as not yet started ("… and you unlock …"); without
 * targets it returns just the lead. The page uses `unlockParts` so started targets can
 * be worded "can finish" and rendered as links.
 */
export function unlockSentence(
  missingDueNames: readonly string[],
  missingMasterNames: readonly string[],
  targetNames: readonly string[] = []
): string {
  const parts = unlockParts(
    missingDueNames,
    missingMasterNames,
    targetNames.map((name) => ({ id: name, name, started: false }))
  );
  if (!targetNames.length) return parts.lead;
  return `${parts.lead} ${joinNames(parts.unlockTargets.map((t) => t.name))}.`;
}

/**
 * What unlocks next: not-yet-mastered topics whose direct prerequisites are frontier-ready
 * except for a small set (one to three topics; a due prerequisite is part of the set).
 * Dealing with exactly that set — checking the due ones, mastering the rest — unlocks them.
 * Groups are ordered by set size, then by name, so the closest unlocks come first.
 * Mastered and due topics are never targets: mastering a prerequisite again does not
 * unlock or finish a topic already mastered — if its prerequisite slipped, it surfaces
 * as worth rechecking (topic-row note and map outline) instead. A group left with no
 * targets after that exclusion is dropped entirely.
 */
export function unlocksNext(
  concepts: readonly ConceptSummary[],
  edges: readonly Edge[],
  projectedDueIds: readonly string[] = [],
  subjectId?: string
): UnlockGroup[] {
  if (subjectId) concepts = concepts.filter((c) => c.subject_id === subjectId);
  const byId = new Map(concepts.map((c) => [c.id, c]));
  const done = frontierReadyIds(concepts, projectedDueIds);
  const prereqs = directPrerequisites(concepts, edges);
  const groups = new Map<string, { missingIds: string[]; unlockIds: string[] }>();
  for (const c of concepts) {
    if (done.has(c.id)) continue;
    // Mastered (incl. projected-due) and stored-due topics are not unlock targets.
    if (c.status === "mastered" || c.status === "due") continue;
    const missing = (prereqs.get(c.id) ?? []).filter((id) => !done.has(id)).sort();
    if (missing.length === 0 || missing.length > 3) continue;
    const key = missing.join("\n");
    const group = groups.get(key) ?? { missingIds: missing, unlockIds: [] };
    group.unlockIds.push(c.id);
    groups.set(key, group);
  }
  const name = (id: string) => byId.get(id)?.name ?? id;
  const projected = new Set(projectedDueIds);
  const isDue = (id: string) => byId.get(id)?.status === "due" || projected.has(id);
  return [...groups.values()]
    .map((g) => ({
      missingIds: g.missingIds,
      unlockIds: [...g.unlockIds].sort((a, b) => name(a).localeCompare(name(b)))
    }))
    .sort((a, b) => a.missingIds.length - b.missingIds.length || a.missingIds.join().localeCompare(b.missingIds.join()))
    .map((g) => {
      // Partition by id before mapping to names: two missing topics can share one name
      // (one due, one not), and a name-based re-split would drop the non-due namesake.
      const dueIds = g.missingIds.filter(isDue);
      const masterIds = g.missingIds.filter((id) => !isDue(id));
      return {
        missingNames: g.missingIds.map(name),
        missingDueNames: dueIds.map(name),
        missingMasterNames: masterIds.map(name),
        unlockNames: g.unlockIds.map(name),
        unlockIds: g.unlockIds,
        targets: g.unlockIds.map((id) => ({
          id,
          name: name(id),
          started: byId.get(id)?.status !== "not_started"
        }))
      };
    });
}

/**
 * Mastery gained and lost by study day, for the History section: transitions to mastered
 * (not from a due review) count as gained; transitions from mastered or due to needing
 * practice again count as lost. Days are the study-local days the panels already carry.
 */
export function progressByDay(
  history: readonly { day: string; from: string; to: string }[]
): [string, { mastered: number; lost: number }][] {
  const days = new Map<string, { mastered: number; lost: number }>();
  for (const h of history) {
    const gained = h.to === "mastered" && h.from !== "due";
    const lost = h.to === "slipped" && (h.from === "mastered" || h.from === "due");
    if (!gained && !lost) continue;
    const counts = days.get(h.day) ?? { mastered: 0, lost: 0 };
    if (gained) counts.mastered++;
    if (lost) counts.lost++;
    days.set(h.day, counts);
  }
  return [...days].sort(([a], [b]) => a.localeCompare(b));
}

/** Wrap a topic name into lines of at most `maxChars` characters, splitting long words. */
export function wrapLabel(name: string, maxChars = 18): string[] {
  const words = name.trim().split(/\s+/).filter(Boolean);
  const lines: string[] = [];
  let line = "";
  const pushLong = (word: string) => {
    let rest = word;
    while (rest.length > maxChars) {
      lines.push(rest.slice(0, maxChars));
      rest = rest.slice(maxChars);
    }
    line = rest;
  };
  for (const word of words) {
    if (word.length > maxChars) {
      if (line) lines.push(line);
      line = "";
      pushLong(word);
    } else if (!line) {
      line = word;
    } else if (line.length + 1 + word.length <= maxChars) {
      line += ` ${word}`;
    } else {
      lines.push(line);
      line = word;
    }
  }
  if (line) lines.push(line);
  return lines.length ? lines : [name];
}
