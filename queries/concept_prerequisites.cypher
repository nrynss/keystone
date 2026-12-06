// Transitive prerequisites of one concept, nearest first (bounded walk).
MATCH path = (c:Concept {id: $id})-[:REQUIRES*1..12]->(pre:Concept)
WITH pre, min(length(path)) AS depth
RETURN pre.id AS id, pre.name AS name, pre.status AS status, depth
ORDER BY depth, id
