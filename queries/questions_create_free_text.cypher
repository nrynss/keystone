// A free-text question, graded by the model against $key_rubric (stored as the question's key,
// so it is hidden until an answer is recorded, like every key). Free-text answers are weaker
// evidence: they are recorded with grader 'model' and never count towards mastery.
// Refuses (no row, nothing written) for an unknown concept or a null or empty prompt or rubric.
// $now is UTC RFC 3339 with a Z.
// A null or empty $id is refused too; grade.rs checks ids further (grade::check_id).
MATCH (c:Concept {id: $concept_id})
WHERE c.retired_at IS NULL AND $now IS NOT NULL AND $prompt IS NOT NULL AND $id IS NOT NULL AND $id <> ''
  AND $key_rubric IS NOT NULL AND trim($key_rubric) <> ''
CREATE (q:Question {id: $id, kind: 'free_text', prompt: $prompt,
                    created_at: datetime($now)})-[:TESTS]->(c)
CREATE (q)-[:HAS_KEY]->(:AnswerKey {kind: 'free_text', rubric: $key_rubric,
                                    created_at: datetime($now)})
RETURN q.id AS id, q.kind AS kind, c.id AS concept_id
