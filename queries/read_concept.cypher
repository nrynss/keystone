MATCH (c:Concept {id: $id})
OPTIONAL MATCH (c)-[:REQUIRES]->(pre:Concept)
WITH c, collect(DISTINCT pre.id) AS prerequisites
OPTIONAL MATCH (c)<-[:REQUIRES]-(dep:Concept)
WITH c, prerequisites, collect(DISTINCT dep.id) AS required_by
OPTIONAL MATCH (c)<-[:TESTS]-(q:Question)
RETURN c.id AS id, c.name AS name, c.description AS description, c.status AS status,
       c.dependents AS dependents, prerequisites, required_by, count(q) AS questions
