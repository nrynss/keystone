// Grades one answer to an mcq, numeric or short_exact question against its stored key and
// records it, in one statement: the key never leaves the store before the answer is written,
// and it is returned (key_* columns) only in this row, after the write.
// Rust (grade::submit_answer) parses the answer first; this statement takes the parsed form:
//   mcq          $choice  the option id (trimmed, lower-cased); must be one of q.choice_ids
//   numeric      $number  a finite float; correct when |$number - k.value| <= k.tolerance plus a
//                         rounding allowance of 1e-12 times the larger magnitude, so an answer
//                         written exactly on the boundary (2.6 for 2.5 +/- 0.1) is accepted
//   short_exact  $exact   the answer normalised keeping case, $folded the same lower-cased;
//                         the key's case_sensitive flag picks one, which must be in k.normalized
// Refuses (no row, nothing written) when the question is unknown or free_text (use
// record_answer), when $answered_at or $verbatim is null, or when the parsed input for the kind
// is missing or invalid; `correct` is therefore never null on a Keystone-graded answer.
// grader is 'keystone', question_kind is copied from the question, and day is the student's
// local date, computed here from $answered_at and Meta.timezone (callers never pass a day).
// $answered_at is UTC RFC 3339 with a Z. seq comes from the Meta counter.
MATCH (q:Question {id: $question_id})-[:HAS_KEY]->(k:AnswerKey), (meta:Meta {key: 'keystone'})
WHERE $answered_at IS NOT NULL AND $verbatim IS NOT NULL
  AND q.kind IN ['mcq', 'numeric', 'short_exact']
WITH q, k, meta,
     CASE q.kind
       WHEN 'mcq' THEN
         CASE WHEN $choice IN q.choice_ids THEN $choice = k.choice END
       WHEN 'numeric' THEN
         CASE WHEN abs($number) <= 1.7976931348623157e308
              THEN abs($number - k.value) <= k.tolerance + 1.0e-12 *
                   CASE WHEN abs($number) > abs(k.value) THEN abs($number) ELSE abs(k.value) END
         END
       WHEN 'short_exact' THEN
         CASE WHEN $exact <> '' AND $folded <> ''
              THEN (CASE WHEN k.case_sensitive THEN $exact ELSE $folded END) IN k.normalized
         END
     END AS correct
WHERE correct IS NOT NULL
WITH q, k, meta, correct, meta.seq + 1 AS n
SET meta.seq = n
CREATE (a:Answer {id: $id, verbatim: $verbatim, correct: correct, grader: 'keystone',
                  question_kind: q.kind, answered_at: datetime($answered_at),
                  day: toString(date(datetime({datetime: datetime($answered_at),
                                               timezone: meta.timezone}))),
                  seq: n})-[:ANSWERS]->(q)
RETURN a.id AS id, q.id AS question_id, a.question_kind AS question_kind,
       a.correct AS correct, a.grader AS grader, a.day AS day, a.seq AS seq,
       k.choice AS key_choice, k.value AS key_value, k.tolerance AS key_tolerance,
       k.accepted AS key_accepted, k.case_sensitive AS key_case_sensitive
