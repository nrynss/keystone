// The subject of one concept, if it has one yet (a store opened read-only may predate
// subjects). Zero rows for an unknown concept; one row with nulls for an unlinked one.
MATCH (c:Concept {id: $id})
OPTIONAL MATCH (c)-[:IN_SUBJECT]->(s:Subject)
RETURN s.id AS subject_id, s.name AS subject_name, s.created_at AS subject_created_at
