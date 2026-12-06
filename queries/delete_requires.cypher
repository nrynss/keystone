// Removes (from)-[:REQUIRES]->(to). No row (and nothing written) when there is no such edge.
MATCH (a:Concept {id: $from})-[r:REQUIRES]->(b:Concept {id: $to})
DELETE r
RETURN a.id AS from, b.id AS to
