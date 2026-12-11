// Records one answer to a free_text question, as given, for the model to grade. Keystone grades
// every other kind itself (submit_answer); this is the only way an answer with grader 'model'
// is written, and the only grader it writes.
// The answer is stored ungraded (correct null) and the rubric is returned (key_rubric) in this
// row, after the write: it is the question's key, so it is hidden until an answer exists. The
// model then grades with questions_grade_free_text. Model-graded answers are weaker evidence:
// record_mastery_change never links them and questions_evidence never lists them.
// Refuses (no row, nothing written) when the question is unknown or not free_text, or when
// $answered_at or $verbatim is null. day is the student's local date, computed here from
// $answered_at and Meta.timezone (callers never pass a day). $answered_at is UTC RFC 3339 with
// a Z. question_kind is copied from the Question. seq comes from the Meta counter, incremented in
// this statement, and orders answers that share a timestamp.
// A null or empty $id is refused too; grade.rs checks ids further (grade::check_id).
MATCH (q:Question {id: $question_id})-[:HAS_KEY]->(k:AnswerKey), (meta:Meta {key: 'keystone'}), (q)-[:TESTS]->(c:Concept)
WHERE c.retired_at IS NULL AND $answered_at IS NOT NULL AND $verbatim IS NOT NULL AND $id IS NOT NULL AND $id <> ''
  AND q.kind = 'free_text'
WITH q, k, meta, meta.seq + 1 AS n
SET meta.seq = n
CREATE (a:Answer {id: $id, verbatim: $verbatim, correct: null, grader: 'model',
                  question_kind: q.kind, answered_at: datetime($answered_at),
                  day: toString(date(datetime({datetime: datetime($answered_at),
                                               timezone: meta.timezone}))),
                  seq: n})-[:ANSWERS]->(q)
RETURN a.id AS id, q.id AS question_id, a.question_kind AS question_kind,
       a.correct AS correct, a.grader AS grader, a.day AS day, a.seq AS seq,
       k.rubric AS key_rubric
