// Mastery evidence for one concept: the Keystone-graded answers to the questions that TEST it,
// oldest first (by seq). Model-graded free-text answers are left out: they are weaker evidence
// and never promote a concept, on their own or otherwise. The ladder (T2.2) reads this.
MATCH (a:Answer)-[:ANSWERS]->(q:Question)-[:TESTS]->(c:Concept {id: $concept_id})
WHERE a.grader = 'keystone'
RETURN a.id AS id, a.seq AS seq, q.id AS question_id, a.question_kind AS question_kind,
       a.correct AS correct, a.answered_at AS answered_at, a.day AS day
ORDER BY seq
