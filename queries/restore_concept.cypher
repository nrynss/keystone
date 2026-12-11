// Restores a retired concept: clears `retired_at`, so the concept and its stored REQUIRES edges
// count again. No row (and nothing written) when the concept is unknown or not retired:
// `graph::restore_concept` treats not-retired as an idempotent no-op before calling this.
MATCH (c:Concept {id: $id})
WHERE c.retired_at IS NOT NULL
SET c.retired_at = null
RETURN c.id AS id, c.retired_at AS retired_at
