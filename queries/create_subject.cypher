// Idempotent on id: a repeat keeps the existing subject and returns `created` false.
// $now is UTC RFC 3339 with a Z; a null $now writes nothing.
WITH 1 AS ok WHERE $now IS NOT NULL
OPTIONAL MATCH (old:Subject {id: $id})
WITH old IS NULL AS created
MERGE (s:Subject {id: $id})
  ON CREATE SET s.name = $name,
                s.created_at = datetime($now)
RETURN s.id AS id, s.name AS name, s.created_at AS created_at, created
