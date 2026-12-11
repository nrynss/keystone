// Every concept's id, stored dependents count and retired_at (null when not retired), unordered:
// the dependents recompute diffs its new counts against these and writes only the ones that
// changed, counting only the effective graph (non-retired concepts and their edges).
MATCH (c:Concept)
RETURN c.id AS id, c.dependents AS dependents, c.retired_at AS retired_at
