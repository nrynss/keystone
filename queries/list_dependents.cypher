// Every concept's id and stored dependents count, unordered: the dependents recompute diffs its
// new counts against these and writes only the ones that changed.
MATCH (c:Concept)
RETURN c.id AS id, c.dependents AS dependents
