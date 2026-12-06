// Records one answer as given. Grading happens before this call.
// Refuses (no row, nothing written) when:
//   - the question is unknown,
//   - $grader is not 'keystone' or 'model',
//   - $grader is 'keystone' and the question is free_text (Keystone cannot grade free text),
//   - $answered_at or $day is null.
// $answered_at is UTC RFC 3339 with a Z. $day is the student's local date (ISO, from
// answered_at and Meta.timezone, computed in Rust: time::local_day).
// question_kind is copied from the Question, never passed in. seq comes from the Meta counter,
// incremented in this statement, and orders answers that share a timestamp.
// `correct` may be null for ungraded free text.
MATCH (q:Question {id: $question_id}), (meta:Meta {key: 'keystone'})
WHERE $answered_at IS NOT NULL AND $day IS NOT NULL
  AND $grader IN ['keystone', 'model']
  AND NOT (q.kind = 'free_text' AND $grader = 'keystone')
WITH q, meta, meta.seq + 1 AS n
SET meta.seq = n
CREATE (a:Answer {id: $id, verbatim: $verbatim, correct: $correct, grader: $grader,
                  question_kind: q.kind, answered_at: datetime($answered_at), day: $day,
                  seq: n})-[:ANSWERS]->(q)
RETURN a.id AS id, q.id AS question_id, a.correct AS correct, a.question_kind AS question_kind,
       a.day AS day, a.seq AS seq
