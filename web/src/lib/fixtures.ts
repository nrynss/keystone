// Fixtures shaped like the Rust API's responses (see tests/it/dashboard.rs), for the tests.
import type { AnswersResponse, ConceptDetail, ConceptsResponse } from "./types";

export const conceptsFixture: ConceptsResponse = {
  student: "ann",
  concepts: [
    { id: "fractions", name: "Fractions", status: "mastered", dependents: 1 },
    { id: "ratios", name: "Ratios", status: "not_started", dependents: 0 }
  ],
  edges: [{ from: "ratios", to: "fractions" }]
};

export const answersFixture: AnswersResponse = {
  student: "ann",
  total: 2,
  answers: [
    {
      id: "a2",
      seq: 2,
      concept_id: "fractions",
      question_id: "q1",
      question_kind: "short_exact",
      verbatim: "0.5 <img src=x onerror=alert(1)>",
      correct: true,
      grader: "keystone",
      answered_at: "2026-12-01T11:00:00Z",
      day: "2026-12-01"
    },
    {
      id: "a1",
      seq: 1,
      concept_id: "fractions",
      question_id: "q1",
      question_kind: "short_exact",
      verbatim: "0.4",
      correct: null,
      grader: "model",
      answered_at: "2026-12-01T10:00:00Z",
      day: "2026-12-01"
    }
  ]
};

export const detailFixture: ConceptDetail = {
  student: "ann",
  concept: {
    id: "ratios",
    name: "Ratios",
    description: "Comparing quantities",
    status: "not_started",
    dependents: 0,
    review_interval_days: 3,
    last_correct_at: null,
    mastered_at: null,
    slipped_at: null,
    prerequisites: ["fractions"],
    required_by: [],
    questions: 0
  },
  history: [],
  prerequisites: [{ id: "fractions", name: "Fractions", status: "mastered", depth: 1, via: "ratios" }],
  dependents: []
};

export const json = (body: unknown, status = 200): Response =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
