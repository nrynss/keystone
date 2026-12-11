// Every question with the concept it tests, for dumps and listings. Never returns a key.
// choice_ids and choices are the mcq options (ids and texts, in order), null for other kinds.
MATCH (q:Question)-[:TESTS]->(c:Concept)
WHERE c.retired_at IS NULL
RETURN q.id AS id, q.kind AS kind, q.prompt AS prompt, q.choice_ids AS choice_ids,
       q.choices AS choices, c.id AS concept_id
ORDER BY id
