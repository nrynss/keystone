MATCH (c:Concept {id: $id})
OPTIONAL MATCH (c)-[:REQUIRES]->(pre:Concept)
  WHERE c.retired_at IS NULL AND pre.retired_at IS NULL
WITH c, collect(DISTINCT pre.id) AS prerequisites
OPTIONAL MATCH (c)<-[:REQUIRES]-(dep:Concept)
  WHERE c.retired_at IS NULL AND dep.retired_at IS NULL
WITH c, prerequisites, collect(DISTINCT dep.id) AS required_by
OPTIONAL MATCH (c)<-[:TESTS]-(q:Question)
RETURN c.id AS id, c.name AS name, c.description AS description, c.status AS status,
       c.dependents AS dependents, c.review_interval_days AS review_interval_days,
       c.last_correct_at AS last_correct_at, c.mastered_at AS mastered_at,
       c.slipped_at AS slipped_at, c.retired_at AS retired_at, prerequisites, required_by, count(q) AS questions
