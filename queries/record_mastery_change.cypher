// Moves a concept to status $to and writes the MasteryChange that explains it,
// linked to the concept and to each evidence Answer named in $evidence.
MATCH (c:Concept {id: $concept_id})
CREATE (m:MasteryChange {id: $id, from: c.status, to: $to, at: datetime($at), reason: $reason})-[:OF]->(c)
SET c.status = $to
WITH m
OPTIONAL MATCH (a:Answer) WHERE a.id IN $evidence
FOREACH (x IN CASE WHEN a IS NULL THEN [] ELSE [a] END | CREATE (m)-[:EVIDENCE]->(x))
WITH m, count(a) AS evidence
RETURN m.id AS id, m.from AS from, m.to AS to, evidence
