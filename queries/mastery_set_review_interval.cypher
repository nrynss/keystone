// Sets a concept's review_interval_days. Refuses (no row, nothing written) an unknown
// concept, a null interval, or an interval < 1.
MATCH (c:Concept {id: $concept_id})
WHERE $review_interval_days IS NOT NULL
  AND $review_interval_days >= 1
SET c.review_interval_days = $review_interval_days
RETURN c.id AS id, c.review_interval_days AS review_interval_days
