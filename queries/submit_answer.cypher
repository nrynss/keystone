// Grades one answer to an mcq, numeric or short_exact question against its stored key and
// records it, in one statement: the key never leaves the store before the answer is written,
// and it is returned (key_* columns) only in this row, after the write.
// Rust (grade::submit_answer) parses the answer first; this statement takes the parsed form:
//   mcq          $choice  the option id (trimmed, lower-cased); must be one of q.choice_ids
//   numeric      $number  a finite float; with tolerance 0, correct only when exactly equal;
//                         otherwise when |$number - k.value| <= k.tolerance plus a rounding
//                         allowance of one machine epsilon times (|$number| + |k.value| +
//                         k.tolerance), a bound on the error the decimal-to-binary conversion of
//                         the three numbers and the subtraction can introduce, so an answer
//                         written exactly on the boundary (2.6 for 2.5 +/- 0.1) is accepted.
//                         An infinite difference (|$number - k.value| overflows) is wrong, and
//                         the allowance is summed term by term (each finite) and used only when
//                         the widened bound is finite, so inf <= inf never marks an answer right
//   short_exact  $exact   the answer normalised keeping case, $folded the same lower-cased;
//                         the key's case_sensitive flag picks one, which must be in k.normalized
// Refuses (no row, nothing written) when the question is unknown or free_text (use
// record_answer), when $answered_at or $verbatim is null, or when the parsed input for the kind
// is missing or invalid; `correct` is therefore never null on a Keystone-graded answer.
// grader is 'keystone', question_kind is copied from the question, and day is the student's
// local date, computed here from $answered_at and Meta.timezone (callers never pass a day).
// $answered_at is UTC RFC 3339 with a Z. seq comes from the Meta counter.
// A null or empty $id is refused too; grade.rs checks ids further (grade::check_id).
// Trust: this statement cannot check that $choice/$number/$exact/$folded were parsed from
// $verbatim. grade::submit_answer is the only supported entry point; running this by name
// (queries::run) with hand-made parameters can store a verbatim that does not match its grade.
MATCH (q:Question {id: $question_id})-[:HAS_KEY]->(k:AnswerKey), (meta:Meta {key: 'keystone'}), (q)-[:TESTS]->(c:Concept)
WHERE c.retired_at IS NULL AND $answered_at IS NOT NULL AND $verbatim IS NOT NULL AND $id IS NOT NULL AND $id <> ''
  AND q.kind IN ['mcq', 'numeric', 'short_exact']
WITH q, k, meta,
     CASE q.kind
       WHEN 'mcq' THEN
         CASE WHEN $choice IN q.choice_ids THEN $choice = k.choice END
       WHEN 'numeric' THEN
         CASE WHEN NOT abs($number) <= 1.7976931348623157e308 THEN null
              WHEN k.tolerance = 0.0 THEN $number = k.value
              ELSE abs($number - k.value) <= 1.7976931348623157e308
                   AND (abs($number - k.value) <= k.tolerance
                        OR (k.tolerance + 2.220446049250313e-16 * abs($number)
                              + 2.220446049250313e-16 * abs(k.value)
                              + 2.220446049250313e-16 * k.tolerance <= 1.7976931348623157e308
                            AND abs($number - k.value) <= k.tolerance
                              + 2.220446049250313e-16 * abs($number)
                              + 2.220446049250313e-16 * abs(k.value)
                              + 2.220446049250313e-16 * k.tolerance))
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
