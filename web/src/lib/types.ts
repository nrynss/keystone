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
