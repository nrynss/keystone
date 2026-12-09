MATCH (s:Concept {id: $source})<-[r:TESTS]-(q:Question), (t:Concept {id: $target})
MERGE (q)-[:TESTS]->(t)
DELETE r
RETURN q.id AS id
