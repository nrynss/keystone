// The effective graph's concepts: a retired concept (retired_at set) is excluded; its node,
// questions and history stay in the store and are reached by id-specific reads instead.
// subject_id/subject_name are the concept's subject (#59), null on a store opened
// read-only that predates subjects.
MATCH (c:Concept)
WHERE c.retired_at IS NULL
OPTIONAL MATCH (c)-[:IN_SUBJECT]->(s:Subject)
RETURN c.id AS id, c.name AS name, c.status AS status, c.dependents AS dependents,
       s.id AS subject_id, s.name AS subject_name
ORDER BY c.name, c.id
