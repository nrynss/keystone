// Sets a concept's review_interval_days. Refuses (no row, nothing written) an unknown
// concept, a null or non-integer interval, or an integer outside 1..=36_500.
MATCH (c:Concept {id: $concept_id})
WHERE c.retired_at IS NULL AND $review_interval_days IS :: INTEGER NOT NULL
  AND $review_interval_days >= 1
  AND $review_interval_days <= 36500
SET c.review_interval_days = $review_interval_days
RETURN c.id AS id, c.review_interval_days AS review_interval_days
