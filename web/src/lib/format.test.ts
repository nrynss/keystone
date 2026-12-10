import { describe, expect, it } from "vitest";
import {
  ASSISTANT_CTA,
  buildToday,
  failureText,
  formatChecklist,
  groupTopics,
  joinNames,
  localDay,
  parseDevFlag,
  progressByDay,
  statusLabel,
  topicGroupOf,
  topicNotes,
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
      "This student's store is open in another Keystone process; close that session or use its dashboard."
    );
    expect(text).not.toContain("Could not load");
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
  it("treats a topic due for review as mastered for readiness", () => {
    const groups = groupTopics(concepts, edges, ["plain"]);
    expect(groups[1].topics.map((t) => t.concept.id)).toContain("lists");
  });
  it("an empty student has four empty groups with when-they-fill sentences", () => {
    const groups = groupTopics([], []);
    expect(groups.every((g) => g.topics.length === 0 && g.empty.length > 0)).toBe(true);
  });
});

describe("formatChecklist and topicNotes", () => {
  it("formats score, days and questions as plain progress", () => {
    expect(formatChecklist(checklist("plain"), "practising")).toBe("Score 5/8 · Days 1/3 · Questions 2/2");
    expect(formatChecklist(undefined, "practising")).toBe("");
    expect(formatChecklist(null)).toBe("");
  });
  it("a mastered topic shows complete", () => {
    const done = checklist("fractions", {
      distinct_days: { current: 3, required: 3, met: true },
      spread: { current_secs: 14 * 86_400, required_secs: 14 * 86_400, met: true },
      score: { current: 8, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: true, slips: 0 }
    });
    expect(formatChecklist(done, "mastered")).toBe("Score 8/8 · Days 3/3 · Questions 2/2 — complete");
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
    expect(topicNotes({ status: "due", dueToday: true })).toEqual(["Due for a quick check today."]);
    expect(topicNotes({ status: "mastered", recheckNames: ["Fractions"] })).toEqual([
      "Worth rechecking — Fractions needs practice again first."
    ]);
  });
});

describe("buildToday", () => {
  const nowIso = "2026-12-01T10:00:00Z";
  it("puts due checks and ready topics first, with the days still needed as the reason", () => {
    const plan = buildToday({
      concepts: [concept("plain", "Plain language sentences", "practising"), concept("fractions", "Fractions", "mastered")],
      study: [{ concept_id: "plain", name: "Plain language sentences", status: "practising", last_practiced_at: "2026-11-30T10:00:00Z" }],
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
  it("a topic already practised today, waiting only on another day, gives tomorrow instead", () => {
    const plan = buildToday({
      concepts: [concept("plain", "Plain language sentences", "practising")],
      study: [{ concept_id: "plain", name: "Plain language sentences", status: "practising", last_practiced_at: "2026-12-01T09:00:00Z" }],
      due: [],
      checklists: [
        checklist("plain", {
          distinct_days: { current: 1, required: 3, met: false },
          score: { current: 8, required_practising: 3, required_mastered: 8, practising_met: true, mastered_met: true, slips: 0 }
        })
      ],
      answers: [{ concept_id: "plain", day: "2026-12-01" }],
      nowIso,
      timezone: "UTC"
    });
    expect(plan.items).toEqual([]);
    expect(plan.sentence).toContain("Nothing useful to answer today. Come back on");
    expect(plan.nextDay).toBe("2026-12-02T10:00:00.000Z");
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
      { missingNames: ["Alpha"], unlockNames: ["X topic"], unlockIds: ["x"] },
      { missingNames: ["Alpha", "Beta"], unlockNames: ["Y topic", "Z topic"], unlockIds: ["y", "z"] }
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
  it("nothing unlocks next when everything needed is mastered already", () => {
    expect(unlocksNext([concept("a", "Alpha", "mastered")], [])).toEqual([]);
    expect(unlocksNext([], [])).toEqual([]);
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
