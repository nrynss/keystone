// Updates a concept's ladder timestamps (last_correct_at, mastered_at, slipped_at) to $at
// according to the boolean flags. Refuses an unknown concept or null parameters.
MATCH (c:Concept {id: $concept_id})
WHERE $at IS NOT NULL
  AND $set_last_correct IS NOT NULL
  AND $set_mastered IS NOT NULL
  AND $set_slipped IS NOT NULL
SET c.last_correct_at = CASE WHEN $set_last_correct THEN datetime($at) ELSE c.last_correct_at END,
    c.mastered_at = CASE WHEN $set_mastered THEN datetime($at) ELSE c.mastered_at END,
    c.slipped_at = CASE WHEN $set_slipped THEN datetime($at) ELSE c.slipped_at END
RETURN c.id AS id, c.last_correct_at AS last_correct_at,
       c.mastered_at AS mastered_at, c.slipped_at AS slipped_at
