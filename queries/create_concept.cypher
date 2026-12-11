// Idempotent on id: a repeat keeps the existing concept, its status and its changed fields, and
// returns `created` false
// (use update_concept to correct a name or description).
// The review fields are used by the mastery ladder (T2.2, T2.3): the review interval starts at
// 3 days; the three timestamps are null until the ladder sets them.
// $now is UTC RFC 3339 with a Z; a null $now writes nothing.
WITH 1 AS ok WHERE $now IS NOT NULL AND $name IS NOT NULL AND $description IS NOT NULL
OPTIONAL MATCH (old:Concept {id: $id})
WITH old IS NULL AS created
MERGE (c:Concept {id: $id})
  ON CREATE SET c.name = $name,
                c.description = $description,
                c.status = 'not_started',
                c.dependents = 0,
                c.review_interval_days = 3,
                c.last_correct_at = null,
                c.mastered_at = null,
                c.slipped_at = null,
                c.created_at = datetime($now)
RETURN c.id AS id, c.name AS name, c.status AS status, created, c.retired_at AS retired_at
