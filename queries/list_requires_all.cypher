// Every stored prerequisite edge, including edges touching a retired concept. For
// `graph::merge_concepts`, which must move or drop all of a concept's stored edges; readers use
// `list_requires`, which shows only the effective graph (no retired endpoint).
MATCH (a:Concept)-[:REQUIRES]->(b:Concept)
RETURN a.id AS from, b.id AS to
ORDER BY from, to
