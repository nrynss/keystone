/** The statuses a concept moves through (docs/graph-model.md). */
export const STATUSES = ["not_started", "seen", "practising", "mastered", "slipped", "due"] as const;
export type Status = (typeof STATUSES)[number];

export interface ConceptSummary {
  id: string;
  name: string;
  status: Status;
  dependents: number;
  /** The concept's subject (#59); absent/null on older responses and pre-subject stores. */
  subject_id?: string | null;
  subject_name?: string | null;
}

/** One subject (docs/graph-model.md), as the panels API lists them (#59). */
export interface SubjectSummary {
  id: string;
  name: string;
  created_at?: string | null;
  concepts?: number;
  mastered?: number;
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

/** One gate's progress toward mastery, as the panels API reports it. */
export interface GateProgress {
  current: number;
  required: number;
  met: boolean;
}

/**
 * A concept's mastery checklist at the panels snapshot time: score, distinct days and
 * questions, the time spread between practice, and any post-slip rest (`cooldown` in the
 * wire shape; the page calls it resting). Same gate numbers as `why.gates`, for every
 * concept instead of only the selected one. Optional so older responses still parse.
 */
export interface Checklist {
  concept_id: string;
  distinct_days: GateProgress;
  distinct_questions: GateProgress;
  spread: { current_secs: number; required_secs: number; met: boolean };
  score: { current: number; required_practising: number; required_mastered: number; practising_met: boolean; mastered_met: boolean; slips: number };
  cooldown: { in_cooldown: boolean; cooldown_until: string | null; required_hours: number };
}

export interface Panels {
  at: string;
  projected_due_ids: string[];
  queries: Record<string, string>;
  timezone: string;
  checklists?: Checklist[];
  /** Every subject in the record (#59); absent on older responses. */
  subjects?: SubjectSummary[];
  study: { concept_id: string; name: string; status: Status; explanation: string; rests_on_path: string[]; dependents?: number; evidence_count?: number; last_practiced_at?: string | null; days_since_last_practice?: number | null; subject_id?: string | null; subject_name?: string | null }[];
  risk: { concept_id: string; name: string; slipped_prerequisites: {name: string; path: string[]}[] }[];
  risk_ids: string[];
  total_risk: number;
  warnings: { concept_id: string; name: string; status: Status; dependents: number; message: string }[];
  total_load_bearing: number;
  due: { concept_id: string; name: string; due_at: string | null; subject_id?: string | null; subject_name?: string | null }[]; total_due: number;
  questions: { id: string; prompt: string }[];
  history: { id: string; concept_id: string; name: string; seq: number; from: Status; to: Status; at: string; day: string; score: number; distinct_questions: number; distinct_days: number; spread_met: boolean; cooldown_until: string | null }[];
  why: null | { gates: { distinct_days: Gate; distinct_questions: Gate; spread: {current_secs: number; required_secs: number; met: boolean}; score: {current: number; required_practising: number; required_mastered: number; practising_met: boolean; mastered_met: boolean; slips: number}; cooldown: {in_cooldown: boolean; cooldown_until: string | null; required_hours: number} }; blocking_chains: string[][] };
}
interface Gate { current: number; required: number; met: boolean }
