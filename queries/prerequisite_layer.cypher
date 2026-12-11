// One layer of the prerequisite walk: the direct prerequisites of every concept in $frontier,
// one row per edge (`via` is the frontier concept that requires `id`).
// Driven from Rust (graph_walk::walk) with a visited set, so each concept is expanded once.
// A single variable-length query would enumerate paths, which is exponential on diamond-heavy
// graphs, and a depth cap would silently truncate long chains.
// UNWIND then MATCH on {id: fid} seeks the Concept.id index once per frontier id. The T1.1 form,
// `MATCH (c)-[:REQUIRES]->(p) WHERE c.id IN $frontier`, expanded every REQUIRES edge in the
// store and filtered, so a layer cost O(edges) instead of O(frontier).
UNWIND $frontier AS fid
MATCH (c:Concept {id: fid})-[:REQUIRES]->(p:Concept)
WHERE c.retired_at IS NULL AND p.retired_at IS NULL
RETURN p.id AS id, p.name AS name, p.status AS status, c.id AS via
ORDER BY id, via
