// Never returns the key.
MATCH (q:Question {id: $id})-[:TESTS]->(c:Concept)
RETURN q.id AS id, q.kind AS kind, q.prompt AS prompt, q.choices AS choices, c.id AS concept_id
