// Soft-retires one concept: sets `retired_at` (UTC RFC 3339 with a Z, from Rust). The node, its
// questions, answers and MasteryChange history are all kept; read queries exclude a retired
// concept and its REQUIRES edges from the effective graph (see docs/graph-model.md, "Retiring
// concepts"). No row (and nothing written) when the concept is unknown or already retired:
// `graph::retire_concept` treats already-retired as an idempotent no-op before calling this.
MATCH (c:Concept {id: $id})
WHERE $now IS NOT NULL AND c.retired_at IS NULL
SET c.retired_at = datetime($now)
RETURN c.id AS id, c.retired_at AS retired_at
