// Corrects a concept's name and description. Returns no row (and writes nothing) for an
// unknown id or a null name or description. Never touches status or the ladder fields.
MATCH (c:Concept {id: $id})
WHERE $name IS NOT NULL AND $description IS NOT NULL
SET c.name = $name, c.description = $description
RETURN c.id AS id, c.name AS name, c.description AS description, c.status AS status
