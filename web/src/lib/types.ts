/** The statuses a concept moves through (docs/graph-model.md). */
export const STATUSES = ["not_started", "seen", "practising", "mastered", "slipped", "due"] as const;
export type Status = (typeof STATUSES)[number];

export interface ConceptSummary {
  id: string;
  name: string;
  status: Status;
  dependents: number;
}

export interface Edge {
  from: string;
  to: string;
}

export interface ConceptsResponse {
  student: string;
  concepts: ConceptSummary[];
  edges: Edge[];
}

export interface Reached {
  id: string;
  name: string | null;
  status: Status | null;
  depth: number;
  via: string;
}

export interface ConceptDetail {
  student: string;
  concept: {
    id: string;
    name: string;
    description: string;
    status: Status;
    dependents: number;
    review_interval_days: number;
    last_correct_at: string | null;
    mastered_at: string | null;
    slipped_at: string | null;
    prerequisites: string[];
    required_by: string[];
    questions: number;
  };
  history: {
    id: string;
    seq: number;
    from: Status;
    to: Status;
    at: string;
    reason: string;
    evidence: string[];
  }[];
  prerequisites: Reached[];
  dependents: Reached[];
}

export interface Answer {
  id: string;
  seq: number;
  concept_id: string;
  question_id: string;
  question_kind: string;
  verbatim: string;
  correct: boolean | null;
  grader: string;
  answered_at: string;
  day: string;
}

export interface AnswersResponse {
  student: string;
  total: number;
  answers: Answer[];
}

export interface StudentsResponse {
  students: string[];
}

export interface Panels {
  at: string;
  projected_due_ids: string[];
  queries: Record<string, string>;
  timezone: string;
  study: { concept_id: string; name: string; status: Status; explanation: string; rests_on_path: string[] }[];
  risk: { concept_id: string; name: string; slipped_prerequisites: {name: string; path: string[]}[] }[];
  risk_ids: string[];
  total_risk: number;
  warnings: { concept_id: string; name: string; status: Status; dependents: number; message: string }[];
  total_load_bearing: number;
  due: { concept_id: string; name: string; due_at: string | null }[]; total_due: number;
  questions: { id: string; prompt: string }[];
  history: { id: string; concept_id: string; name: string; seq: number; from: Status; to: Status; at: string; day: string; score: number; distinct_questions: number; distinct_days: number; spread_met: boolean; cooldown_until: string | null }[];
  why: null | { gates: { distinct_days: Gate; distinct_questions: Gate; spread: {current_secs: number; required_secs: number; met: boolean}; score: {current: number; required_mastered: number; mastered_met: boolean}; cooldown: {in_cooldown: boolean; cooldown_until: string | null; required_hours: number} }; blocking_chains: string[][] };
}
interface Gate { current: number; required: number; met: boolean }
