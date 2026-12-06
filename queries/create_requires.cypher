// (from)-[:REQUIRES]->(to): `to` is a prerequisite of `from`.
// No row is returned (and nothing is written) when either concept is missing,
// when from = to, or when the edge would close a cycle.
MATCH (a:Concept {id: $from}), (b:Concept {id: $to})
WHERE a <> b AND NOT EXISTS { (b)-[:REQUIRES*1..12]->(a) }
MERGE (a)-[:REQUIRES]->(b)
RETURN a.id AS from, b.id AS to
