// Every subject, with its live (non-retired) concept counts: a retired concept keeps its
// IN_SUBJECT edge for history but counts nowhere. Subjects whose concepts are all retired
// (or which have none yet) still appear, with zero counts.
MATCH (s:Subject)
OPTIONAL MATCH (c:Concept)-[:IN_SUBJECT]->(s)
  WHERE c.retired_at IS NULL
RETURN s.id AS id, s.name AS name, s.created_at AS created_at,
       count(c) AS concepts,
       count(CASE WHEN c.status = 'mastered' THEN 1 END) AS mastered
ORDER BY s.name, s.id
