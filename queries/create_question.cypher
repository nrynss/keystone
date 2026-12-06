// The key is fixed here and is never returned by read queries (only read_question_key, for grading).
MATCH (c:Concept {id: $concept_id})
CREATE (q:Question {id: $id, kind: $kind, prompt: $prompt, key: $key, choices: $choices,
                    created_at: datetime($now)})-[:TESTS]->(c)
RETURN q.id AS id, c.id AS concept_id
