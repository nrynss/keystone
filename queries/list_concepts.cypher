MATCH (c:Concept)
RETURN c.id AS id, c.name AS name, c.status AS status, c.dependents AS dependents
ORDER BY c.name, c.id
