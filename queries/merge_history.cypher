MATCH (s:Concept {id: $source})<-[r:OF]-(m:MasteryChange), (t:Concept {id: $target})
MERGE (m)-[:OF]->(t)
DELETE r
RETURN m.id AS id
