// Status changes of one concept with their evidence, oldest first.
MATCH (m:MasteryChange)-[:OF]->(c:Concept {id: $id})
OPTIONAL MATCH (m)-[:EVIDENCE]->(a:Answer)
WITH m, collect(a.id) AS evidence
RETURN m.id AS id, m.from AS from, m.to AS to, m.at AS at, m.reason AS reason, evidence
ORDER BY at, id
