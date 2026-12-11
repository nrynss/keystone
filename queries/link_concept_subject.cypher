// Give one concept its subject (Concept-[:IN_SUBJECT]->Subject, mirroring FROM_MATERIAL).
// Refuses (no row) when the concept already has a subject: a concept belongs to exactly one.
MATCH (c:Concept {id: $concept_id}), (s:Subject {id: $subject_id})
WHERE NOT EXISTS { (c)-[:IN_SUBJECT]->(:Subject) }
MERGE (c)-[:IN_SUBJECT]->(s)
RETURN c.id AS concept_id, s.id AS subject_id
