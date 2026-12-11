// Every effective prerequisite edge, for drawing the concept graph: an edge touching a retired
// concept does not count (list_requires_all shows every stored edge).
MATCH (a:Concept)-[:REQUIRES]->(b:Concept)
WHERE a.retired_at IS NULL AND b.retired_at IS NULL
RETURN a.id AS from, b.id AS to
ORDER BY from, to
