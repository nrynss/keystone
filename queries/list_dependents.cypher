// Every concept's id, stored dependents count, retired_at (null when not retired) and
// subject (#59, null on a pre-subject store), unordered: the dependents recompute diffs its
// new counts against these and writes only the ones that changed, counting only the
// effective graph (non-retired concepts and their edges).
MATCH (c:Concept)
OPTIONAL MATCH (c)-[:IN_SUBJECT]->(s:Subject)
RETURN c.id AS id, c.dependents AS dependents, c.retired_at AS retired_at,
       s.id AS subject_id, s.name AS subject_name
