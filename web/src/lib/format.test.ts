import { describe, expect, it } from "vitest";
import {
  ASSISTANT_CTA,
  addCalendarDays,
  blockerSplit,
  buildToday,
  countLayoutCrossings,
  estimateTextWidth,
  failureText,
  formatChecklist,
  groupTopics,
  joinNames,
  layoutTopicMap,
  localDay,
  parseDevFlag,
  progressByDay,
  statusLabel,
  topicGroupOf,
  topicNotes,
  unlockParts,
  unlockSentence,
  unlocksNext,
  wrapLabel
} from "./format";
import type { Checklist, ConceptSummary, Edge } from "./types";

const concept = (id: string, name: string, status: ConceptSummary["status"], dependents = 0): ConceptSummary => ({
  id,
  name,
  status,
  dependents
});

const checklist = (concept_id: string, over: Partial<Checklist> = {}): Checklist => ({
  concept_id,
  distinct_days: { current: 1, required: 3, met: false },
  distinct_questions: { current: 2, required: 2, met: true },
  spread: { current_secs: 0, required_secs: 14 * 86_400, met: false },
  score: { current: 5, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: false, slips: 0 },
  cooldown: { in_cooldown: false, cooldown_until: null, required_hours: 48 },
  ...over
});

describe("failureText", () => {
  it("names a student that does not exist", () => {
    expect(failureText({ code: "not_found", message: "no student `bo`" }, "bo")).toBe("No student called “bo”.");
  });
  it("explains a store held by another Keystone process, without the server's wording or a path", () => {
    const text = failureText({ code: "store_in_use", message: "anything" }, "ann");
    expect(text).toBe(
      "This student's page is open in another Keystone window; close that window, or use the dashboard from that window."
    );
    expect(text).not.toContain("Could not load");
    // The plain window wording carries none of the banned internal terms (the e2e banned
    // list guards the default view; this failure-only string is guarded here instead).
    expect(text).not.toMatch(/process|store/i);
    expect(failureText({ code: "not_found", message: "x" }, "ann")).not.toMatch(/process|store/i);
  });
  it("shows the server's message for anything else", () => {
    expect(failureText({ code: "internal", message: "internal error" }, "ann")).toBe("Could not load: internal error");
  });
});

describe("plain words", () => {
  it("statusLabel uses student words, never the stored names", () => {
    expect(statusLabel("not_started")).toBe("Not started yet");
    expect(statusLabel("seen")).toBe("Started");
    expect(statusLabel("practising")).toBe("Practising");
    expect(statusLabel("mastered")).toBe("Mastered");
    expect(statusLabel("slipped")).toBe("Needs practice again");
    expect(statusLabel("due")).toContain("Mastered");
    for (const s of ["not_started", "slipped"]) expect(statusLabel(s)).not.toContain("_");
  });
  it("the shared assistant wording is exactly the agreed sentence", () => {
    expect(ASSISTANT_CTA).toBe("Open your assistant and say Keystone review");
  });
  it("parseDevFlag is on only for an explicit stored yes", () => {
    expect(parseDevFlag("1")).toBe(true);
    expect(parseDevFlag("true")).toBe(true);
    expect(parseDevFlag("0")).toBe(false);
    expect(parseDevFlag(null)).toBe(false);
    expect(parseDevFlag(undefined)).toBe(false);
  });
  it("joinNames joins plain lists", () => {
    expect(joinNames([])).toBe("");
    expect(joinNames(["A"])).toBe("A");
    expect(joinNames(["A", "B"])).toBe("A and B");
    expect(joinNames(["A", "B", "C"])).toBe("A, B and C");
  });
  it("localDay uses the store timezone", () => {
    // 2026-12-01T23:30Z is already 2 Dec in Pacific/Auckland.
    expect(localDay("2026-12-01T23:30:00Z", "Pacific/Auckland")).toBe("2026-12-02");
    expect(localDay("2026-12-01T23:30:00Z", "UTC")).toBe("2026-12-01");
    expect(localDay("2026-12-01T23:30:00Z", "Bogus/Zone")).toBe("2026-12-01");
  });
  it("wrapLabel keeps the full name, wrapped", () => {
    expect(wrapLabel("Plain language sentences")).toEqual(["Plain language", "sentences"]);
    expect(wrapLabel("Fractions")).toEqual(["Fractions"]);
    expect(wrapLabel("Supercalifragilistic")).toEqual(["Supercalifragilist", "ic"]);
    expect(wrapLabel("A  very   long topic name here").join(" ")).toContain("very");
  });
});

describe("groupTopics", () => {
  const concepts = [
    concept("fractions", "Fractions", "mastered"),
    concept("plain", "Plain language sentences", "practising"),
    concept("started", "Started topic", "seen"),
    concept("again", "Needs again", "slipped"),
    concept("ratios", "Ratios", "not_started"),
    concept("lists", "Lists and tables", "not_started")
  ];
  const edges: Edge[] = [
    { from: "ratios", to: "fractions" },
    { from: "lists", to: "plain" }
  ];
  it("maps every stored status to a student group", () => {
    expect(topicGroupOf("mastered", true)).toBe("mastered");
    expect(topicGroupOf("due", true)).toBe("mastered");
    expect(topicGroupOf("practising", false)).toBe("practising");
    expect(topicGroupOf("seen", false)).toBe("practising");
    expect(topicGroupOf("slipped", false)).toBe("practising");
    expect(topicGroupOf("not_started", true)).toBe("ready");
    expect(topicGroupOf("not_started", false)).toBe("not-ready");
  });
  it("groups, names what is still missing, and keeps page order", () => {
    const groups = groupTopics(concepts, edges);
    expect(groups.map((g) => g.id)).toEqual(["practising", "ready", "not-ready", "mastered"]);
    const byGroup = Object.fromEntries(groups.map((g) => [g.id, g.topics.map((t) => t.concept.id)]));
    expect(byGroup["practising"]).toEqual(["again", "plain", "started"]);
    expect(byGroup["ready"]).toEqual(["ratios"]);
    expect(byGroup["not-ready"]).toEqual(["lists"]);
    expect(byGroup["mastered"]).toEqual(["fractions"]);
    expect(groups[2].topics[0].missingNames).toEqual(["Plain language sentences"]);
  });
  it("a prerequisite due for review does not make its dependent ready (canonical frontier)", () => {
    const duePrereq = [
      concept("fractions", "Fractions", "due"),
      concept("ratios", "Ratios", "not_started")
    ];
    const dueEdges: Edge[] = [{ from: "ratios", to: "fractions" }];
    const groups = groupTopics(duePrereq, dueEdges);
    expect(groups[2].topics.map((t) => t.concept.id)).toEqual(["ratios"]);
    expect(groups[2].topics[0].missingNames).toEqual(["Fractions"]);
    expect(groups[2].topics[0].missingDueNames).toEqual(["Fractions"]);
    // The due topic itself is still grouped under Mastered.
    expect(groups[3].topics.map((t) => t.concept.id)).toEqual(["fractions"]);
  });
  it("a projected-due prerequisite (stored mastered) does not count as done either", () => {
    const masteredPrereq = [
      concept("fractions", "Fractions", "mastered"),
      concept("ratios", "Ratios", "not_started")
    ];
    const masteredEdges: Edge[] = [{ from: "ratios", to: "fractions" }];
    // Not projected due: truly frontier-ready.
    expect(groupTopics(masteredPrereq, masteredEdges)[1].topics.map((t) => t.concept.id)).toEqual(["ratios"]);
    // Projected due: check it first today, so the dependent is Not ready yet here.
    const projected = groupTopics(masteredPrereq, masteredEdges, ["fractions"]);
    expect(projected[2].topics.map((t) => t.concept.id)).toEqual(["ratios"]);
    expect(projected[2].topics[0].missingDueNames).toEqual(["Fractions"]);
  });
  it("an empty student has four empty groups with when-they-fill sentences", () => {
    const groups = groupTopics([], []);
    expect(groups.every((g) => g.topics.length === 0 && g.empty.length > 0)).toBe(true);
  });
});

describe("formatChecklist and topicNotes", () => {
  it("formats score, days and questions as plain progress", () => {
    expect(formatChecklist(checklist("plain"), "practising")).toBe("Score 5/8 · Days 1/3 · Questions ✓");
    expect(formatChecklist(undefined, "practising")).toBe("");
    expect(formatChecklist(null)).toBe("");
  });
  it("a mastered topic shows complete", () => {
    const done = checklist("fractions", {
      distinct_days: { current: 3, required: 3, met: true },
      spread: { current_secs: 14 * 86_400, required_secs: 14 * 86_400, met: true },
      score: { current: 8, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: true, slips: 0 }
    });
    expect(formatChecklist(done, "mastered")).toBe("Score ✓ · Days ✓ · Questions ✓ — complete");
  });
  it("a met or exceeded gate shows a tick, not numbers (no 11/8 or 3/2)", () => {
    const over = checklist("plain", {
      distinct_days: { current: 4, required: 3, met: true },
      distinct_questions: { current: 3, required: 2, met: true },
      score: { current: 11, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: true, slips: 0 }
    });
    expect(formatChecklist(over, "practising")).toBe("Score ✓ · Days ✓ · Questions ✓");
  });
  it("notes say come back tomorrow after practising today, answer today otherwise", () => {
    const cl = checklist("plain");
    expect(topicNotes({ status: "practising", checklist: cl, practisedToday: true })).toEqual([
      "Come back tomorrow for day 2 of 3."
    ]);
    expect(topicNotes({ status: "practising", checklist: cl, practisedToday: false })).toEqual([
      "Answer today for day 2 of 3."
    ]);
  });
  it("notes name resting, prerequisites first, due and worth-rechecking", () => {
    const resting = checklist("again", {
      cooldown: { in_cooldown: true, cooldown_until: "2026-12-03T10:00:00Z", required_hours: 48 }
    });
    expect(topicNotes({ status: "slipped", checklist: resting, timezone: "UTC" })[0]).toContain("Resting until");
    expect(topicNotes({ status: "not_started", missingNames: ["Fractions", "Decimals"] })).toEqual([
      "Master Fractions and Decimals first."
    ]);
    expect(topicNotes({ status: "due", dueToday: true })).toEqual(["Mastered. Due for a quick check today."]);
    expect(topicNotes({ status: "mastered", recheckNames: ["Fractions"] })).toEqual([
      "Mastered.",
      "Worth rechecking — Fractions needs practice again first."
    ]);
  });
  it("mastered topics never read as not-yet-mastered, even with spacing unmet on paper", () => {
    // Spread required grows with the subject span, so a sticky-mastered topic can show
    // spread unmet; its note must still say mastered, with no gate-deficit wording.
    const cl = checklist("frac", {
      distinct_days: { current: 3, required: 3, met: true },
      distinct_questions: { current: 2, required: 2, met: true },
      spread: { current_secs: 3 * 86_400, required_secs: 14 * 86_400, met: false },
      score: { current: 11, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: true, slips: 0 }
    });
    const mastered = topicNotes({ status: "mastered", checklist: cl });
    expect(mastered).toEqual(["Mastered."]);
    expect(mastered.join(" ")).not.toMatch(/spacing|more days|before it counts/);
    expect(topicNotes({ status: "due", checklist: cl, dueToday: true })).toEqual([
      "Mastered. Due for a quick check today."
    ]);
    // Stored due reads the same even without the dueToday flag.
    expect(topicNotes({ status: "due", checklist: cl })).toEqual(["Mastered. Due for a quick check today."]);
    // Worth-rechecking still applies alongside, without gate wording.
    expect(topicNotes({ status: "mastered", checklist: cl, recheckNames: ["Decimals"] })).toEqual([
      "Mastered.",
      "Worth rechecking — Decimals needs practice again first."
    ]);
  });
  it("notes say check a due prerequisite first, master the others", () => {
    expect(
      topicNotes({
        status: "not_started",
        missingNames: ["Fractions", "Decimals"],
        missingDueNames: ["Fractions"]
      })
    ).toEqual(["Check Fractions first.", "Master Decimals first."]);
  });
  it("resting wins over spacing, and practising today suppresses the spacing note", () => {
    const spacingOnly = checklist("plain", {
      distinct_days: { current: 3, required: 3, met: true },
      spread: { current_secs: 12 * 86_400, required_secs: 14 * 86_400, met: false },
      score: { current: 8, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: true, slips: 0 }
    });
    expect(topicNotes({ status: "practising", checklist: spacingOnly, practisedToday: false })).toEqual([
      "Needs 2 more days of spacing before it counts as mastered."
    ]);
    expect(topicNotes({ status: "practising", checklist: spacingOnly, practisedToday: true })).toEqual([]);
    const resting = checklist("plain", {
      ...spacingOnly,
      cooldown: { in_cooldown: true, cooldown_until: "2026-12-03T10:00:00Z", required_hours: 48 }
    });
    const notes = topicNotes({ status: "slipped", checklist: resting, timezone: "UTC" });
    expect(notes).toHaveLength(1);
    expect(notes[0]).toContain("Resting until");
  });
});

describe("addCalendarDays", () => {
  it("adds calendar days in the study timezone across daylight-saving changes", () => {
    // 31 Oct 2026 noon in New York (EDT); the next calendar day is noon EST after fall-back.
    expect(addCalendarDays("2026-10-31T16:00:00Z", 1, "America/New_York")).toBe("2026-11-01T17:00:00.000Z");
    // Spring forward: 7 Mar noon EST -> 8 Mar noon EDT.
    expect(addCalendarDays("2026-03-07T17:00:00Z", 1, "America/New_York")).toBe("2026-03-08T16:00:00.000Z");
    expect(addCalendarDays("2026-12-01T10:00:00Z", 2, "UTC")).toBe("2026-12-03T12:00:00.000Z");
    expect(addCalendarDays("2026-12-01T10:00:00Z", 1, "Bogus/Zone")).toBe("2026-12-02T12:00:00.000Z");
  });
});

describe("buildToday", () => {
  const nowIso = "2026-12-01T10:00:00Z";
  it("puts due checks and ready topics first, with the days still needed as the reason", () => {
    const plan = buildToday({
      concepts: [concept("plain", "Plain language sentences", "practising"), concept("fractions", "Fractions", "mastered")],
      study: [{ concept_id: "plain", name: "Plain language sentences", status: "practising" }],
      due: [{ concept_id: "fractions", name: "Fractions" }],
      checklists: [checklist("plain", { distinct_days: { current: 1, required: 3, met: false } })],
      answers: [],
      nowIso,
      timezone: "UTC"
    });
    expect(plan.items.map((i) => i.id)).toEqual(["fractions", "plain"]);
    expect(plan.items[1].reason).toBe("2 more days to master Plain language sentences.");
    expect(plan.sentence).toBe("You have 2 topics to answer today.");
    expect(plan.nextDay).toBeNull();
  });
  it("a topic already practised today (correct, Keystone-graded), waiting only on another day, gives the next useful day instead", () => {
    const plan = buildToday({
      concepts: [concept("plain", "Plain language sentences", "practising")],
      study: [{ concept_id: "plain", name: "Plain language sentences", status: "practising" }],
      due: [],
      checklists: [
        checklist("plain", {
          distinct_days: { current: 1, required: 3, met: false },
          spread: { current_secs: 14 * 86_400, required_secs: 14 * 86_400, met: true },
          score: { current: 8, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: true, slips: 0 }
        })
      ],
      answers: [{ concept_id: "plain", day: "2026-12-01", correct: true, grader: "keystone" }],
      nowIso,
      timezone: "UTC"
    });
    expect(plan.items).toEqual([]);
    expect(plan.sentence).toContain("Nothing useful to answer today. Come back on");
    // Earliest useful day, not the completion estimate: tomorrow's answer adds distinct
    // day 2 of 3 (mastery itself still needs a further day after that).
    expect(plan.nextDay).toBe("2026-12-02T12:00:00.000Z");
  });
  it("a wrong answer today does not count as practised for the distinct-day gate", () => {
    const cl = checklist("plain", {
      distinct_days: { current: 2, required: 3, met: false },
      spread: { current_secs: 14 * 86_400, required_secs: 14 * 86_400, met: true },
      score: { current: 8, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: true, slips: 0 }
    });
    const plan = buildToday({
      concepts: [concept("plain", "Plain language sentences", "practising")],
      study: [{ concept_id: "plain", name: "Plain language sentences", status: "practising" }],
      due: [],
      checklists: [cl],
      answers: [{ concept_id: "plain", day: "2026-12-01", correct: false, grader: "keystone" }],
      nowIso,
      timezone: "UTC"
    });
    expect(plan.items.map((i) => i.id)).toEqual(["plain"]);
    expect(plan.items[0].reason).toBe("1 more day to master Plain language sentences.");
    // And the row note (with the correctly-filtered practisedToday=false) says answer today.
    expect(topicNotes({ status: "practising", checklist: cl, practisedToday: false })).toEqual([
      "Answer today for day 3 of 3."
    ]);
  });
  it("a correct model-graded answer today does not count either", () => {
    const cl = checklist("plain", {
      distinct_days: { current: 2, required: 3, met: false },
      spread: { current_secs: 14 * 86_400, required_secs: 14 * 86_400, met: true },
      score: { current: 8, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: true, slips: 0 }
    });
    const plan = buildToday({
      concepts: [concept("plain", "Plain language sentences", "practising")],
      study: [{ concept_id: "plain", name: "Plain language sentences", status: "practising" }],
      due: [],
      checklists: [cl],
      answers: [{ concept_id: "plain", day: "2026-12-01", correct: true, grader: "model" }],
      nowIso,
      timezone: "UTC"
    });
    expect(plan.items.map((i) => i.id)).toEqual(["plain"]);
  });
  it("days met but spacing unmet, already practised today: not offered, next useful day set", () => {
    const cl = checklist("plain", {
      distinct_days: { current: 3, required: 3, met: true },
      spread: { current_secs: 12 * 86_400, required_secs: 14 * 86_400, met: false },
      score: { current: 8, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: true, slips: 0 }
    });
    const base = {
      concepts: [concept("plain", "Plain language sentences", "practising")] as ConceptSummary[],
      study: [{ concept_id: "plain", name: "Plain language sentences", status: "practising" as const }],
      due: [] as never[],
      checklists: [cl],
      nowIso,
      timezone: "UTC"
    };
    const practised = buildToday({
      ...base,
      answers: [{ concept_id: "plain", day: "2026-12-01", correct: true, grader: "keystone" }]
    });
    expect(practised.items).toEqual([]);
    // Earliest useful day (tomorrow advances the spacing), not the +2d completion estimate.
    expect(practised.nextDay).toBe("2026-12-02T12:00:00.000Z");
    const notYet = buildToday({ ...base, answers: [] });
    expect(notYet.items.map((i) => i.reason)).toEqual([
      "Plain language sentences needs 2 more days of spacing to master."
    ]);
  });
  it("a resting topic gives its resting-until day", () => {
    const plan = buildToday({
      concepts: [concept("again", "Fractions", "slipped")],
      study: [{ concept_id: "again", name: "Fractions", status: "slipped" }],
      due: [],
      checklists: [
        checklist("again", { cooldown: { in_cooldown: true, cooldown_until: "2026-12-03T10:00:00Z", required_hours: 48 } })
      ],
      answers: [],
      nowIso,
      timezone: "UTC"
    });
    expect(plan.items).toEqual([]);
    expect(plan.nextDay).toBe("2026-12-03T10:00:00Z");
    expect(plan.sentence).toContain("Come back on");
  });
  it("works without per-topic checklists (older responses)", () => {
    const plan = buildToday({
      concepts: [concept("fractions", "Fractions", "not_started")],
      study: [{ concept_id: "fractions", name: "Fractions", status: "not_started" }],
      due: [],
      nowIso,
      timezone: "UTC"
    });
    expect(plan.items).toEqual([
      { id: "fractions", name: "Fractions", reason: "Ready to practise today.", kind: "study" }
    ]);
  });
  it("empty and all-mastered students get a clear nothing-today sentence", () => {
    expect(buildToday({ concepts: [], study: [], due: [], nowIso, timezone: "UTC" }).sentence).toContain(
      "there are no topics yet"
    );
    const mastered = buildToday({
      concepts: [concept("fractions", "Fractions", "mastered")],
      study: [],
      due: [],
      nowIso,
      timezone: "UTC"
    });
    expect(mastered.sentence).toContain("everything here is mastered");
    expect(mastered.nextDay).toBeNull();
  });
  it("blocked topics point at the Not ready yet group", () => {
    const plan = buildToday({
      concepts: [concept("lists", "Lists and tables", "not_started")],
      study: [],
      due: [],
      nowIso,
      timezone: "UTC"
    });
    expect(plan.sentence).toContain("Not ready yet");
  });
});

describe("unlocksNext", () => {
  const concepts = [
    concept("a", "Alpha", "practising"),
    concept("b", "Beta", "practising"),
    concept("c", "Gamma", "mastered"),
    concept("x", "X topic", "not_started"),
    concept("y", "Y topic", "not_started"),
    concept("z", "Z topic", "not_started")
  ];
  const edges: Edge[] = [
    { from: "x", to: "a" },
    { from: "x", to: "c" },
    { from: "y", to: "a" },
    { from: "y", to: "b" },
    { from: "z", to: "a" },
    { from: "z", to: "b" },
    { from: "z", to: "c" }
  ];
  it("groups topics by the exact set that unlocks them, closest first", () => {
    const groups = unlocksNext(concepts, edges);
    expect(groups).toEqual([
      {
        missingNames: ["Alpha"], missingDueNames: [], missingMasterNames: ["Alpha"],
        unlockNames: ["X topic"], unlockIds: ["x"],
        targets: [{ id: "x", name: "X topic", started: false }]
      },
      {
        missingNames: ["Alpha", "Beta"], missingDueNames: [], missingMasterNames: ["Alpha", "Beta"],
        unlockNames: ["Y topic", "Z topic"], unlockIds: ["y", "z"],
        targets: [
          { id: "y", name: "Y topic", started: false },
          { id: "z", name: "Z topic", started: false }
        ]
      }
    ]);
  });
  it("ignores mastered topics and sets larger than three", () => {
    const more = [
      ...concepts,
      concept("w", "W topic", "not_started"),
      concept("d", "Delta", "practising"),
      concept("e", "Epsilon", "practising")
    ];
    const wider: Edge[] = [
      ...edges,
      { from: "w", to: "a" },
      { from: "w", to: "b" },
      { from: "w", to: "c" },
      { from: "w", to: "d" },
      { from: "w", to: "e" }
    ];
    const groups = unlocksNext(more, wider);
    expect(groups.flatMap((g) => g.unlockIds)).not.toContain("w");
    expect(groups.flatMap((g) => g.unlockIds)).not.toContain("c");
  });
  it("a due prerequisite is still missing: unlocking needs it and the practising one", () => {
    const cs = [
      concept("a", "Alpha", "due"),
      concept("c", "Gamma", "practising"),
      concept("x", "X topic", "not_started")
    ];
    const es: Edge[] = [
      { from: "x", to: "a" },
      { from: "x", to: "c" }
    ];
    const expected = [
      {
        missingNames: ["Alpha", "Gamma"],
        missingDueNames: ["Alpha"],
        missingMasterNames: ["Gamma"],
        unlockNames: ["X topic"],
        unlockIds: ["x"],
        targets: [{ id: "x", name: "X topic", started: false }]
      }
    ];
    expect(unlocksNext(cs, es)).toEqual(expected);
    // Same when Alpha is stored mastered but projected due at the snapshot.
    const projected = [concept("a", "Alpha", "mastered"), concept("c", "Gamma", "practising"), concept("x", "X topic", "not_started")];
    expect(unlocksNext(projected, es, ["a"])).toEqual(expected);
    // And unlocking works once both are truly mastered and not projected.
    const done = [concept("a", "Alpha", "mastered"), concept("c", "Gamma", "mastered"), concept("x", "X topic", "not_started")];
    expect(unlocksNext(done, es)).toEqual([]);
  });
  it("mastered and due targets are excluded; a practising namesake-by-set still finishes", () => {
    const cs = [
      concept("a", "Alpha", "practising"),
      concept("m", "Mastered topic", "mastered"),
      concept("d", "Due topic", "due"),
      concept("p", "Practising topic", "practising")
    ];
    const es: Edge[] = [
      { from: "m", to: "a" },
      { from: "d", to: "a" },
      { from: "p", to: "a" }
    ];
    const groups = unlocksNext(cs, es);
    expect(groups).toHaveLength(1);
    expect(groups[0].unlockIds).toEqual(["p"]);
    expect(groups[0].targets).toEqual([{ id: "p", name: "Practising topic", started: true }]);
    const parts = unlockParts(groups[0].missingDueNames, groups[0].missingMasterNames, groups[0].targets);
    expect(parts.lead).toBe("Master Alpha, then you can finish");
    expect(parts.finishTargets.map((t) => t.name)).toEqual(["Practising topic"]);
    // Projected-due mastered is excluded too (stored mastered, in projectedDueIds).
    const projected = cs.map((c) => (c.id === "m" ? concept("m", "Mastered topic", "mastered") : c));
    expect(unlocksNext(projected, es, ["m"])[0].unlockIds).toEqual(["p"]);
  });
  it("a group whose only target is mastered (or due) is dropped, not rendered empty", () => {
    const cs = [
      concept("a", "Alpha", "practising"),
      concept("m", "Mastered topic", "mastered"),
      concept("d", "Due topic", "due")
    ];
    const es: Edge[] = [
      { from: "m", to: "a" },
      { from: "d", to: "a" }
    ];
    expect(unlocksNext(cs, es)).toEqual([]);
    expect(unlocksNext(cs, es, ["m"])).toEqual([]);
  });
  it("nothing unlocks next when everything needed is mastered already", () => {
    expect(unlocksNext([concept("a", "Alpha", "mastered")], [])).toEqual([]);
    expect(unlocksNext([], [])).toEqual([]);
  });
});

describe("subject filtering (#59)", () => {
  const inSubject = (c: ConceptSummary, subject_id: string): ConceptSummary => ({
    ...c,
    subject_id,
    subject_name: subject_id
  });
  const alpha = inSubject(concept("a1", "Alpha base", "not_started"), "alpha");
  const alphaNext = inSubject(concept("a2", "Alpha next", "not_started"), "alpha");
  const beta = inSubject(concept("b1", "Beta base", "not_started"), "beta");
  const betaNext = inSubject(concept("b2", "Beta next", "not_started"), "beta");
  const all = [alpha, alphaNext, beta, betaNext];
  const edges: Edge[] = [
    { from: "a2", to: "a1" },
    { from: "b2", to: "b1" }
  ];

  it("groupTopics shows only the selected subject's topics", () => {
    const groups = groupTopics(all, edges, [], "alpha");
    const ids = groups.flatMap((g) => g.topics.map((t) => t.concept.id));
    expect(ids.sort()).toEqual(["a1", "a2"]);
    // Omitted: every subject, as before.
    const unfiltered = groupTopics(all, edges);
    expect(unfiltered.flatMap((g) => g.topics).length).toBe(4);
  });

  it("buildToday offers only the selected subject's due checks and study items", () => {
    const plan = buildToday({
      concepts: all,
      study: [
        { concept_id: "a1", name: "Alpha base", status: "not_started", subject_id: "alpha" },
        { concept_id: "b1", name: "Beta base", status: "not_started", subject_id: "beta" }
      ],
      due: [{ concept_id: "b1", name: "Beta base", subject_id: "beta" }],
      nowIso: "2026-12-01T10:00:00Z",
      timezone: "UTC",
      subjectId: "alpha"
    });
    expect(plan.items.map((i) => i.id)).toEqual(["a1"]);
  });

  it("unlocksNext restricts its groups to the selected subject", () => {
    const groups = unlocksNext(all, edges, [], "beta");
    expect(groups.map((g) => g.unlockIds)).toEqual([["b2"]]);
    expect(groups[0].missingNames).toEqual(["Beta base"]);
  });
});

describe("unlockSentence", () => {
  it("all-master set reads Master … and you unlock …", () => {
    expect(unlockSentence([], ["Alpha"], ["X topic"])).toBe("Master Alpha and you unlock X topic.");
    expect(unlockSentence([], ["Alpha", "Beta"], ["X topic"])).toBe("Master Alpha and Beta and you unlock X topic.");
  });
  it("all-due set reads Check … and you unlock …", () => {
    expect(unlockSentence(["Alpha"], [], ["X topic"])).toBe("Check Alpha and you unlock X topic.");
    expect(unlockSentence(["Alpha", "Beta"], [], ["X topic"])).toBe("Check Alpha and Beta and you unlock X topic.");
  });
  it("mixed set checks the due ones and masters the rest", () => {
    expect(unlockSentence(["Alpha"], ["Gamma"], ["X topic"])).toBe("Check Alpha and master Gamma and you unlock X topic.");
    expect(unlockSentence(["A", "B"], ["C", "D"], ["X topic", "Y topic"])).toBe(
      "Check A and B and master C and D and you unlock X topic and Y topic."
    );
  });
  it("without targets it returns just the lead (the page renders linked targets)", () => {
    expect(unlockSentence(["Alpha"], ["Gamma"])).toBe("Check Alpha and master Gamma");
    expect(unlockSentence([], ["Alpha"])).toBe("Master Alpha");
  });
});

describe("unlockParts", () => {
  const t = (name: string, started: boolean) => ({ id: name, name, started });
  it("targets not started: unlock wording, existing form preserved", () => {
    const p = unlockParts([], ["Alpha"], [t("X", false), t("Y", false)]);
    expect(p.lead).toBe("Master Alpha and you unlock");
    expect(p.unlockTargets.map((x) => x.name)).toEqual(["X", "Y"]);
    expect(p.finishTargets).toEqual([]);
  });
  it("targets already started: can-finish wording", () => {
    const p = unlockParts(["Fractions"], [], [t("Plain language sentences", true)]);
    expect(p.lead).toBe("Check Fractions, then you can finish");
    expect(p.unlockTargets).toEqual([]);
    expect(p.finishTargets.map((x) => x.name)).toEqual(["Plain language sentences"]);
  });
  it("mixed targets: unlock the new, finish the started", () => {
    const p = unlockParts(["Fractions"], ["Gamma"], [t("Lists", false), t("Plain", true), t("Tables", false)]);
    expect(p.lead).toBe("Check Fractions and master Gamma, then you unlock");
    expect(p.unlockTargets.map((x) => x.name)).toEqual(["Lists", "Tables"]);
    expect(p.finishTargets.map((x) => x.name)).toEqual(["Plain"]);
  });
  it("no targets: lead is just the check/master clause", () => {
    expect(unlockParts(["Alpha"], ["Gamma"]).lead).toBe("Check Alpha and master Gamma");
  });
  it("unlocksNext marks started targets (seen/practising/slipped/due count as started)", () => {
    const cs = [
      concept("a", "Alpha", "practising"),
      concept("fresh", "Fresh", "not_started"),
      concept("going", "Going", "practising"),
      concept("again", "Again", "slipped")
    ];
    const es: Edge[] = [
      { from: "fresh", to: "a" },
      { from: "going", to: "a" },
      { from: "again", to: "a" }
    ];
    const [group] = unlocksNext(cs, es);
    expect(group.targets).toEqual([
      { id: "again", name: "Again", started: true },
      { id: "fresh", name: "Fresh", started: false },
      { id: "going", name: "Going", started: true }
    ]);
  });
});

describe("blockerSplit", () => {
  const cs = [
    concept("a", "Alpha", "due"),
    concept("b", "Beta", "practising"),
    concept("c", "Gamma", "mastered")
  ];
  it("splits due blockers (stored or projected) from the rest, matching topic-row wording", () => {
    expect(
      blockerSplit(
        [
          { id: "a", name: "Alpha" },
          { id: "b", name: "Beta" },
          { id: "c", name: "Gamma" }
        ],
        cs,
        ["c"]
      )
    ).toEqual({
      missingNames: ["Alpha", "Beta", "Gamma"],
      missingDueNames: ["Alpha", "Gamma"],
      missingMasterNames: ["Beta"]
    });
    // And topicNotes words the split check-first / master-first:
    const split = blockerSplit([{ id: "a", name: "Alpha" }, { id: "b", name: "Beta" }], cs);
    expect(topicNotes({ status: "not_started", ...split })).toEqual([
      "Check Alpha first.",
      "Master Beta first."
    ]);
  });
  it("unknown blockers keep their given name and are not due", () => {
    expect(blockerSplit([{ id: "gone", name: "Gone" }], cs)).toEqual({
      missingNames: ["Gone"],
      missingDueNames: [],
      missingMasterNames: ["Gone"]
    });
  });
});

describe("same-name prerequisites", () => {
  // Two distinct topics share one name: "Fractions" (due) and "Fractions" (practising).
  // The check/master split is by id, so the practising namesake is never dropped.
  const cs = [
    concept("fractions-a", "Fractions", "due"),
    concept("fractions-b", "Fractions", "practising"),
    concept("x", "X topic", "not_started")
  ];
  const es: Edge[] = [
    { from: "x", to: "fractions-a" },
    { from: "x", to: "fractions-b" }
  ];
  it("topic row keeps both names: check the due one, master the other", () => {
    const row = groupTopics(cs, es)[2].topics[0];
    expect(row.missingDueNames).toEqual(["Fractions"]);
    expect(row.missingMasterNames).toEqual(["Fractions"]);
    expect(
      topicNotes({
        status: row.concept.status,
        missingNames: row.missingNames,
        missingDueNames: row.missingDueNames,
        missingMasterNames: row.missingMasterNames
      })
    ).toEqual(["Check Fractions first.", "Master Fractions first."]);
  });
  it("unlocks keeps both names in the sentence", () => {
    const [group] = unlocksNext(cs, es);
    expect(group.missingDueNames).toEqual(["Fractions"]);
    expect(group.missingMasterNames).toEqual(["Fractions"]);
    expect(unlockSentence(group.missingDueNames, group.missingMasterNames, group.unlockNames)).toBe(
      "Check Fractions and master Fractions and you unlock X topic."
    );
  });
});

describe("progressByDay", () => {
  it("counts gained and lost per day, ignoring other transitions", () => {
    expect(
      progressByDay([
        { day: "2026-12-01", from: "practising", to: "mastered" },
        { day: "2026-12-01", from: "practising", to: "mastered" },
        { day: "2026-12-02", from: "due", to: "mastered" },
        { day: "2026-12-02", from: "mastered", to: "slipped" },
        { day: "2026-12-02", from: "seen", to: "practising" }
      ])
    ).toEqual([
      ["2026-12-01", { mastered: 2, lost: 0 }],
      ["2026-12-02", { mastered: 0, lost: 1 }]
    ]);
  });
});

describe("topic map layout (#72)", () => {
  const node = (id: string, name: string, dependents = 0, subject?: [string, string]) => ({
    id,
    name,
    status: "not_started",
    dependents,
    ...(subject ? { subject_id: subject[0], subject_name: subject[1] } : {})
  });
  // Wire edges: `from` is the dependent, `to` the prerequisite it needs first.
  const wire = (dependent: string, prerequisite: string): Edge => ({ from: dependent, to: prerequisite });

  it("depth is the longest prerequisite path; disconnected topics sit at depth 0", () => {
    const layout = layoutTopicMap(
      [node("a", "Alpha"), node("b", "Beta"), node("c", "Gamma"), node("iso", "Alone")],
      [wire("b", "a"), wire("c", "b")]
    );
    const depthOf = Object.fromEntries(layout.nodes.map((n) => [n.id, n.depth]));
    expect(depthOf).toEqual({ a: 0, b: 1, c: 2, iso: 0 });
  });

  it("depth handles a diamond", () => {
    const layout = layoutTopicMap(
      [node("a", "Alpha"), node("b", "Beta"), node("c", "Gamma"), node("d", "Delta")],
      [wire("b", "a"), wire("c", "a"), wire("d", "b"), wire("d", "c")]
    );
    expect(Object.fromEntries(layout.nodes.map((n) => [n.id, n.depth]))).toEqual({ a: 0, b: 1, c: 1, d: 2 });
  });

  it("a cycle (impossible by invariant) is guarded, not looped on", () => {
    const layout = layoutTopicMap([node("a", "Alpha"), node("b", "Beta")], [wire("a", "b"), wire("b", "a")]);
    expect(layout.nodes.map((n) => n.depth)).toEqual([0, 0]);
  });

  it("barycentre ordering cuts crossings versus input order", () => {
    // Input order lists dependents d1,d2,d3 needing p3,p2,p1 — every pair crosses.
    const nodes = [
      node("p1", "One"), node("p2", "Two"), node("p3", "Three"),
      node("d1", "First"), node("d2", "Second"), node("d3", "Third")
    ];
    const edges = [wire("d1", "p3"), wire("d2", "p2"), wire("d3", "p1")];
    const directed = edges.map((e) => ({ source: e.to, target: e.from }));
    const inputOrder = nodes.map((n, i) => ({ id: n.id, depth: i < 3 ? 0 : 1, row: i % 3 }));
    const inputCrossings = countLayoutCrossings(inputOrder, directed);
    expect(inputCrossings).toBe(3);

    const layout = layoutTopicMap(nodes, edges);
    const layer1 = layout.nodes.filter((n) => n.depth === 1).sort((x, y) => x.row - y.row).map((n) => n.id);
    expect(layer1).toEqual(["d3", "d2", "d1"]);
    const laidCrossings = countLayoutCrossings(layout.nodes, layout.edges);
    expect(laidCrossings).toBeLessThan(inputCrossings);
    expect(laidCrossings).toBe(0);
    // With no sweeps the input order (and its crossings) is kept.
    const unswept = layoutTopicMap(nodes, edges, { barycentreSweeps: 0 });
    expect(countLayoutCrossings(unswept.nodes, unswept.edges)).toBe(inputCrossings);
  });

  it("edges run prerequisite to dependent and stop the arrowhead short of the node", () => {
    const layout = layoutTopicMap([node("a", "Alpha", 1), node("b", "Beta")], [wire("b", "a")]);
    const [edge] = layout.edges;
    const source = layout.nodes.find((n) => n.id === "a")!;
    const target = layout.nodes.find((n) => n.id === "b")!;
    expect(edge.source).toBe("a");
    expect(edge.target).toBe("b");
    expect(edge.x1).toBe(source.x + source.width);
    // Trim = (marker 10 − refX 8) + 1px tip gap = 3: the tip lands 1px short
    // of the target edge (see TOPIC_MAP_ARROW_TRIM_PX in format.ts).
    expect(edge.x2).toBe(target.x - 3);
    expect(edge.path.startsWith(`M ${edge.x1} ${edge.y1} C`)).toBe(true);
  });

  it("spacing follows label size, not a fixed cell", () => {
    const short = layoutTopicMap([node("a", "A"), node("b", "B")], [wire("b", "a")]);
    const long = layoutTopicMap(
      [node("a", "Plain language sentences in full"), node("b", "B")],
      [wire("b", "a")]
    );
    const longSource = long.nodes.find((n) => n.id === "a")!;
    const shortSource = short.nodes.find((n) => n.id === "a")!;
    expect(longSource.width).toBeGreaterThan(shortSource.width);
    expect(long.nodes.find((n) => n.id === "b")!.x).toBeGreaterThan(short.nodes.find((n) => n.id === "b")!.x);
    expect(long.width).toBeGreaterThan(short.width);
  });

  it("the width estimator treats wide letters as wider than narrow ones", () => {
    expect(estimateTextWidth("WWWW")).toBeGreaterThan(estimateTextWidth("iiii"));
    expect(estimateTextWidth("WWWW")).toBeGreaterThan(estimateTextWidth("WWWW", 6));
  });

  it("full-width scripts and emoji estimate at a full em per glyph", () => {
    const cjk = "日本語の話題名です";
    expect([...cjk]).toHaveLength(9);
    expect(estimateTextWidth(cjk)).toBe(9 * 12.5);
    expect(estimateTextWidth("😀")).toBe(12.5);
    // A long CJK name wraps by the estimator and still fits a pill.
    const layout = layoutTopicMap([node("a", `${cjk}${cjk}`), node("b", "B")], [wire("b", "a")]);
    const source = layout.nodes.find((n) => n.id === "a")!;
    expect(source.width).toBeLessThanOrEqual(168);
    expect(source.lines.join("")).toBe(`${cjk}${cjk}`);
    for (const line of source.lines) expect(estimateTextWidth(line)).toBeLessThanOrEqual(source.width - 24 + 1);
  });

  it("pill text fits the pill, the full name survives, and a 27-topic subject fits the 36rem box", () => {
    const layerSizes = [6, 8, 7, 6];
    const baseNames = [
      "Fractions and decimals", "Plain language sentences", "Lists and tables",
      "Ratios and rates", "Percentages of amounts", "Reading scales carefully"
    ];
    const nodes: ReturnType<typeof node>[] = [];
    const edges: Edge[] = [];
    layerSizes.forEach((count, depth) => {
      for (let i = 0; i < count; i++) {
        const id = `t${depth}-${i}`;
        nodes.push(node(id, `${baseNames[(depth * 3 + i) % baseNames.length]}`, depth === 0 ? 3 : 0));
        if (depth > 0) edges.push(wire(id, `t${depth - 1}-${i % layerSizes[depth - 1]}`));
      }
    });
    expect(nodes).toHaveLength(27);
    const layout = layoutTopicMap(nodes, edges);
    // 36rem at 16px/rem: the old fixed 170px rows made this graph ~1390px tall.
    expect(layout.height).toBeLessThanOrEqual(36 * 16);
    for (const n of layout.nodes) {
      expect(n.width).toBeLessThanOrEqual(168);
      expect(n.height).toBeLessThanOrEqual(38);
      expect(n.lines.join(" ")).toBe(n.name);
      for (const line of n.lines) expect(estimateTextWidth(line)).toBeLessThanOrEqual(n.width - 24 + 1);
    }
  });

  it("dot style sizes the column for the label beside the dot", () => {
    const layout = layoutTopicMap(
      [node("a", "Plain language sentences", 2), node("b", "B")],
      [wire("b", "a")],
      { nodeStyle: "dot" }
    );
    const source = layout.nodes.find((n) => n.id === "a")!;
    const target = layout.nodes.find((n) => n.id === "b")!;
    expect(source.lines.join(" ")).toBe("Plain language sentences");
    expect(source.radius).toBeGreaterThanOrEqual(3);
    expect(source.radius).toBeLessThanOrEqual(5);
    expect(source.cx).toBeCloseTo(source.x + source.radius);
    expect(source.width).toBeGreaterThanOrEqual(source.labelWidth + 16);
    expect(target.x).toBeGreaterThan(source.x + source.width);
    expect(source.height).toBeLessThanOrEqual(38);
    // The curve leaves from the bottom of the dot and drops steeply under the
    // label, not through it.
    expect(layout.edges[0].x1).toBe(source.cx);
    expect(layout.edges[0].y1).toBe(source.cy + source.radius + 2);
    expect(layout.edges[0].path.startsWith(`M ${source.cx} ${source.cy + source.radius + 2} C ${source.cx} ${source.cy + 44},`)).toBe(true);
  });

  it("subjects lay out as separate groups with no cross-subject edges", () => {
    const nodes = [
      node("a1", "Alpha base", 1, ["alpha", "Alpha"]),
      node("a2", "Alpha next", 0, ["alpha", "Alpha"]),
      node("b1", "Beta base", 1, ["beta", "Beta"]),
      node("b2", "Beta next", 0, ["beta", "Beta"])
    ];
    const edges = [wire("a2", "a1"), wire("b2", "b1"), wire("a2", "b1")];
    const layout = layoutTopicMap(nodes, edges);
    expect(layout.groups.map((g) => g.subjectName)).toEqual(["Alpha", "Beta"]);
    expect(layout.groups.map((g) => g.nodes.map((n) => n.id))).toEqual([["a1", "a2"], ["b1", "b2"]]);
    for (const group of layout.groups) {
      const ids = new Set(group.nodes.map((n) => n.id));
      for (const e of group.edges) {
        expect(ids.has(e.source)).toBe(true);
        expect(ids.has(e.target)).toBe(true);
      }
    }
    expect(layout.edges).toHaveLength(2);
  });
});
