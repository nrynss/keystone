// Evidence log: every answer, newest first.
MATCH (a:Answer)-[:ANSWERS]->(q:Question)-[:TESTS]->(c:Concept)
RETURN a.id AS id, c.id AS concept_id, q.id AS question_id, a.verbatim AS verbatim,
       a.correct AS correct, a.grader AS grader, a.answered_at AS answered_at
ORDER BY answered_at DESC, id
