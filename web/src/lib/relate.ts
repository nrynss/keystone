import type { ConceptSummary, Edge } from "./types";

/**
 * Data for the /relate page. The query excerpts are verbatim lines from `queries/*.cypher`
 * (the omission marker "// …" stands for lines left out); relate.test.ts pins them against
 * the files, so editing a query without updating this page fails the test. The sample
 * returns were measured on a read-only copy of `samples/algebra.rl` through Keystone's own
 * read APIs at the sample's last answer (2026-11-01T15:49:41Z).
 */
export const QUERY_FILE_COUNT = 87;

/** Marks lines omitted from an excerpt (never a line of a query file). */
export const OMISSION = "// …";

export interface RelateExample {
  id: string;
  /** The plain-words question, as a student might ask it in chat. */
  question: string;
  /** File under queries/ the excerpt comes from. */
  queryFile: string;
  excerptLines: string[];
  /** What the query returns on the sample guide (measured, see module note). */
  result: string[];
}

export const RELATE_EXAMPLES: RelateExample[] = [
  {
    id: "next",
    question: "What should I study next?",
    queryFile: "next_to_study.cypher",
    excerptLines: [
      "// Frontier concepts ready to study: not mastered, with every direct prerequisite mastered.",
      OMISSION,
      "MATCH (c:Concept)",
      "WHERE c.status <> 'mastered' AND c.retired_at IS NULL",
      OMISSION,
      "OPTIONAL MATCH (c)-[:REQUIRES]->(p:Concept)",
      "  WHERE p.retired_at IS NULL",
      "WITH c, s, collect(p) AS prereqs",
      "WHERE all(p IN prereqs WHERE p.status = 'mastered')",
      "OPTIONAL MATCH (a:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(c)",
      "  WHERE a.grader = 'keystone'",
      "WITH c, s, max(a.answered_at) AS last_practiced_at, count(DISTINCT a) AS evidence_count"
    ],
    result: [
      "Algebraic expressions (slipped, needed afterwards by 6 topics, 25 Keystone-graded answers) first — slipped topics come before everything else.",
      "Then Graphing lines (practising, last practised 2026-10-26, 12 answers).",
      "Nothing else is on the frontier: every other unmastered topic still waits on one of these two or on Solving equations, which is due for a check."
    ]
  },
  {
    id: "why",
    question: "Why isn't Graphing lines mastered — and what is holding it back?",
    queryFile: "why.cypher",
    excerptLines: [
      "MATCH (c:Concept {id: $id})",
      "OPTIONAL MATCH (c)-[:REQUIRES]->(pre:Concept)",
      "  WHERE c.retired_at IS NULL AND pre.retired_at IS NULL",
      "WITH c, collect(DISTINCT pre.id) AS prerequisites",
      "OPTIONAL MATCH (c)<-[:REQUIRES]-(dep:Concept)",
      "  WHERE c.retired_at IS NULL AND dep.retired_at IS NULL",
      "WITH c, prerequisites, collect(DISTINCT dep.id) AS required_by",
      OMISSION,
      "OPTIONAL MATCH (a:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(c)",
      "  WHERE a.grader = 'keystone'"
    ],
    result: [
      "Graphing lines is practising: 12 Keystone-graded answers, but correct answers on only 2 of the 3 days mastery needs, over a 108,352-second spread against 1,209,600 seconds (14 days) required. Its score is 8, which meets the number — the days and the spread do not.",
      "Blocking it are Solving equations (due for a check) and, through it, Algebraic expressions (slipped): the chain is Graphing lines → Linear functions → Solving equations → Algebraic expressions."
    ]
  },
  {
    id: "at-risk",
    question: "What is at risk because a topic I need has slipped?",
    queryFile: "at_risk.cypher",
    excerptLines: [
      "// Mastered concepts that transitively depend on a slipped prerequisite (bounded to depth 12",
      OMISSION,
      "MATCH (s:Concept {status: 'slipped'})<-[:REQUIRES*1..12]-(m:Concept {status: 'mastered'})",
      "WHERE s.retired_at IS NULL AND m.retired_at IS NULL",
      "RETURN DISTINCT m.id AS concept_id, m.name AS concept_name, m.dependents AS dependents,",
      "       s.id AS slipped_id, s.name AS slipped_name, s.slipped_at AS slipped_at"
    ],
    result: [
      "Linear functions is mastered, but it rests — two steps down, through Solving equations — on Algebraic expressions, which slipped at 2026-11-01T15:23:21Z. That is the sample's one at-risk mastered topic.",
      "The load-bearing warnings from the same store: “Algebraic expressions holds up 6 concepts and is slipping” and “Solving equations holds up 5 concepts and is due for review.”"
    ]
  },
  {
    id: "recall",
    question: "I'm confused about fractions — what is this about, and what do I need first?",
    queryFile: "recall.cypher",
    excerptLines: [
      "// Vector half: hits above the calibrated floor, best first (ties by id).",
      "CALL {",
      "  MATCH (v:Concept)",
      "  SEARCH v IN (VECTOR INDEX concept_embedding FOR vector($embedding, $dim, FLOAT32) LIMIT $candidates)",
      "    SCORE AS vs",
      OMISSION,
      "// Keyword half: BM25 over name and description, skipped when there are no terms.",
      "CALL {",
      "  WITH $terms AS t",
      "  WITH t WHERE t <> ''",
      "  MATCH (k:Concept)",
      "  SEARCH k IN (FULLTEXT INDEX concept_text FOR t LIMIT $candidates) SCORE AS ks",
      OMISSION,
      "// Layer 1.",
      "CALL (f0, visited0) {",
      "  UNWIND f0 AS f",
      "  WITH f WHERE $depth >= 1",
      "  MATCH (a:Concept {id: f.id})-[:REQUIRES]->(b:Concept)",
      "  WHERE NOT b.id IN visited0 AND b.retired_at IS NULL"
    ],
    result: [
      "Search text: “fractions” — one word, in the student's question above. Ran on the sample copy with the real embedding model loaded: the vector half ran, but the sample's topics carry no vectors, so no cosine came back — the hits below are the keyword half's, with the walk.",
      "Fractions (direct hit, BM25 1.185, relevance 1.0 for that one-word search) and Decimals (“Fractions written in base ten”, BM25 1.079), then Arithmetic, reached one REQUIRES hop down from Fractions."
    ]
  },
  {
    id: "evidence",
    question: "Show me the evidence that Percentages is mastered.",
    queryFile: "questions_evidence.cypher",
    excerptLines: [
      "MATCH (a:Answer)-[:ANSWERS]->(q:Question)-[:TESTS]->(c:Concept {id: $concept_id})",
      "WHERE a.grader = 'keystone'",
      "RETURN a.id AS id, a.seq AS seq, q.id AS question_id, a.question_kind AS question_kind,",
      "       a.correct AS correct, a.answered_at AS answered_at, a.day AS day",
      "ORDER BY seq"
    ],
    result: [
      "One link in the chain: answer a00246 — “Taking 50% of a number is the same as what?”, correct, answered 2026-10-25T08:03:59Z — answers question percent-2, which tests Percentages.",
      "That answer is one of the four linked as evidence on mastery change m00256, which moved Percentages from practising to mastered at 2026-10-25T08:03:59Z (score 9, 3 questions across 3 days, spread met).",
      "Percentages has 8 Keystone-graded answers in the sample; the evidence query returns those, oldest first, and leaves out the model-graded free-text answers."
    ]
  }
];

/**
 * A slice of the sample guide's prerequisite graph (samples/algebra.rl): the four topics,
 * with their real statuses and dependents counts, and the highlighted path
 * Percentages → Ratios → Fractions. Percentages also requires Decimals (the edge that is
 * present but not on the highlighted path).
 */
export const SAMPLE_SLICE_CONCEPTS: ConceptSummary[] = [
  { id: "fractions", name: "Fractions", status: "mastered", dependents: 9 },
  { id: "ratios", name: "Ratios", status: "mastered", dependents: 5 },
  { id: "percent", name: "Percentages", status: "mastered", dependents: 1 },
  { id: "decimals", name: "Decimals", status: "mastered", dependents: 2 }
];

export const SAMPLE_SLICE_EDGES: Edge[] = [
  { from: "ratios", to: "fractions" },
  { from: "decimals", to: "fractions" },
  { from: "percent", to: "decimals" },
  { from: "percent", to: "ratios" }
];

export const SAMPLE_SLICE_HIGHLIGHTED_NODES = ["percent", "ratios", "fractions"];

/** `from->to` keys in SAMPLE_SLICE_EDGES' own convention (dependent -> prerequisite). */
export const SAMPLE_SLICE_HIGHLIGHTED_EDGES = ["percent->ratios", "ratios->fractions"];

/**
 * Upstream Relate issues this page links to, verified against the GitHub API on
 * 2026-12-11 (state and title as of that date). #1707's COMBINE fix and #1708's parameter
 * bounds are on Relate's main branch behind preview opt-ins, per the maintainers' comments
 * on those issues; neither is in a release. #1424 is closed.
 */
export const UPSTREAM_ISSUES = [
  {
    n: 1424,
    title: "OPTIONAL MATCH with an unbounded variable-length pattern (Walker strategy) slows with total store size; the bounded form and plain MATCH stay flat",
    state: "closed",
    note: "Filed from Keystone's reproduction; the fix was confirmed by rerunning it on Relate 1.6.0. Keystone keeps its bounded walks anyway (see “What Relate 1.6.0 lacks” below)."
  },
  {
    n: 1706,
    title: "`Database::open_with`: an option to open a writable store only if it already exists",
    state: "open",
    note: "A read path must never create a student's store; until Relate offers that mode, Keystone checks the file and takes its own lock first (see src/store.rs)."
  },
  {
    n: 1707,
    title: "Hybrid `SEARCH`: support `COMBINE (...) USING WRRF`, with each source's own score",
    state: "open",
    note: "The COMBINE regression from 1.6.0 is fixed on main behind the hybrid-search preview (the maintainers cite #1660 on the issue); per-source scores are not exposed yet, so recall still fuses two CALL halves itself."
  },
  {
    n: 1708,
    title: "Allow a parameter as a variable-length bound: `*1..$depth`",
    state: "open",
    note: "On main behind the varlen-param-bounds preview (the maintainers cite #1639 / ADR-0869 on the issue), not in a release; recall's layers stay unrolled for 1.6.0."
  }
] as const;
