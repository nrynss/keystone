// Evidence log: every answer, newest first (by seq, so answers that share a timestamp keep the
// order they were written in).
MATCH (a:Answer)-[:ANSWERS]->(q:Question)-[:TESTS]->(c:Concept)
WHERE c.retired_at IS NULL
RETURN a.id AS id, a.seq AS seq, c.id AS concept_id, q.id AS question_id,
       a.question_kind AS question_kind, a.verbatim AS verbatim, a.correct AS correct,
       a.grader AS grader, a.answered_at AS answered_at, a.day AS day
ORDER BY seq DESC
