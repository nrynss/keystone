// (from)-[:REQUIRES]->(to): `to` is a prerequisite of `from`. `created` is false when the edge
// already existed (MERGE keeps it).
// No row is returned (and nothing is written) when either concept is missing,
// when from = to, or when the edge would close a cycle of any length.
// The cycle check is an unbounded existential walk. It must be shortestPath: a plain
// `EXISTS { (b)-[:REQUIRES*1..]->(a) }` enumerates paths when no path exists, which took
// 30 s on a 4 x 13 diamond DAG, while shortestPath takes microseconds.
MATCH (a:Concept {id: $from}), (b:Concept {id: $to})
WHERE a <> b AND a.retired_at IS NULL AND b.retired_at IS NULL
  AND NOT EXISTS { MATCH p = shortestPath((b)-[:REQUIRES*1..]->(a)) RETURN p } // walk-exempt: existential cycle check
WITH a, b, EXISTS { (a)-[:REQUIRES]->(b) } AS existed
MERGE (a)-[:REQUIRES]->(b)
RETURN a.id AS from, b.id AS to, NOT existed AS created
