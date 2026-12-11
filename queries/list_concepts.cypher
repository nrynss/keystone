// The effective graph's concepts: a retired concept (retired_at set) is excluded; its node,
// questions and history stay in the store and are reached by id-specific reads instead.
MATCH (c:Concept)
WHERE c.retired_at IS NULL
RETURN c.id AS id, c.name AS name, c.status AS status, c.dependents AS dependents
ORDER BY c.name, c.id
