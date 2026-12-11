// Never returns the key. choice_ids and choices are the mcq options (ids and texts, in order),
// null for other kinds.
MATCH (q:Question {id: $id})-[:TESTS]->(c:Concept)
RETURN q.id AS id, q.kind AS kind, q.prompt AS prompt, q.choice_ids AS choice_ids,
       q.choices AS choices, c.id AS concept_id, c.retired_at AS concept_retired_at
