// Updates a concept's ladder timestamps (last_correct_at, mastered_at, slipped_at) monotonically
// (never moving a stored timestamp backward) according to the boolean flags.
// Refuses an unknown concept, null parameters, or non-boolean flags.
MATCH (c:Concept {id: $concept_id})
WHERE c.retired_at IS NULL AND $at IS NOT NULL
  AND $set_last_correct IN [true, false]
  AND $set_mastered IN [true, false]
  AND $set_slipped IN [true, false]
SET c.last_correct_at = CASE
      WHEN $set_last_correct AND (c.last_correct_at IS NULL OR c.last_correct_at < datetime($at))
      THEN datetime($at)
      ELSE c.last_correct_at
    END,
    c.mastered_at = CASE
      WHEN $set_mastered AND (c.mastered_at IS NULL OR c.mastered_at < datetime($at))
      THEN datetime($at)
      ELSE c.mastered_at
    END,
    c.slipped_at = CASE
      WHEN $set_slipped AND (c.slipped_at IS NULL OR c.slipped_at < datetime($at))
      THEN datetime($at)
      ELSE c.slipped_at
    END
RETURN c.id AS id, c.last_correct_at AS last_correct_at,
       c.mastered_at AS mastered_at, c.slipped_at AS slipped_at
