// Every prerequisite edge, for drawing the concept graph.
MATCH (a:Concept)-[:REQUIRES]->(b:Concept)
RETURN a.id AS from, b.id AS to
ORDER BY from, to
