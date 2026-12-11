// Load-bearing concepts (stored dependents > 0) that are currently slipped or due for review.
MATCH (c:Concept)
WHERE c.retired_at IS NULL AND c.dependents > 0 AND c.status IN ['slipped', 'due']
RETURN c.id AS id, c.name AS name, c.status AS status, c.dependents AS dependents,
       c.slipped_at AS slipped_at, c.last_correct_at AS last_correct_at
ORDER BY c.dependents DESC, c.id
