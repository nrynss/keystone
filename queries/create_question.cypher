// The key lives on a separate AnswerKey node, so no query that returns a Question (or follows
// TESTS/ANSWERS) can reach it. Only read_question_key follows HAS_KEY.
// $now is UTC RFC 3339 with a Z; a null $now or $key writes nothing.
MATCH (c:Concept {id: $concept_id})
WHERE $now IS NOT NULL AND $key IS NOT NULL
CREATE (q:Question {id: $id, kind: $kind, prompt: $prompt, choices: $choices,
                    created_at: datetime($now)})-[:TESTS]->(c)
CREATE (q)-[:HAS_KEY]->(:AnswerKey {key: $key, created_at: datetime($now)})
RETURN q.id AS id, c.id AS concept_id
