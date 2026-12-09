MATCH (s:Concept {id: $source})-[r:FROM_MATERIAL]->(m:Material), (t:Concept {id: $target})
MERGE (t)-[:FROM_MATERIAL]->(m)
DELETE r
RETURN m.id AS id
