// One layer of the prerequisite walk: the direct prerequisites of every concept in $frontier.
// Driven from Rust (graph_walk::concept_prerequisites) with a visited set, so each concept is
// expanded once. A single variable-length query would enumerate paths, which is exponential on
// diamond-heavy graphs, and a depth cap would silently truncate long chains.
MATCH (c:Concept)-[:REQUIRES]->(p:Concept)
WHERE c.id IN $frontier
RETURN DISTINCT p.id AS id, p.name AS name, p.status AS status
ORDER BY id
