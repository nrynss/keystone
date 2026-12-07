// Idempotent on id: a repeat keeps the existing material and its fields, returns the stored
// title, and returns `created` false.
// $now is UTC RFC 3339 with a Z; a null $now writes nothing.
WITH 1 AS ok WHERE $now IS NOT NULL
OPTIONAL MATCH (old:Material {id: $id})
WITH old IS NULL AS created
MERGE (m:Material {id: $id})
  ON CREATE SET m.title = $title,
                m.source = $source,
                m.added_at = datetime($now)
RETURN m.id AS id, m.title AS title, created
