// Core state, direct prerequisites/dependents, and Keystone practice summary for one concept.
// Aggregates prerequisites and required_by before matching answers so Cartesian products cannot
// inflate evidence_count. Never touches AnswerKey.
MATCH (c:Concept {id: $id})
OPTIONAL MATCH (c)-[:REQUIRES]->(pre:Concept)
  WHERE c.retired_at IS NULL AND pre.retired_at IS NULL
WITH c, collect(DISTINCT pre.id) AS prerequisites
OPTIONAL MATCH (c)<-[:REQUIRES]-(dep:Concept)
  WHERE c.retired_at IS NULL AND dep.retired_at IS NULL
WITH c, prerequisites, collect(DISTINCT dep.id) AS required_by
OPTIONAL MATCH (c)-[:IN_SUBJECT]->(s:Subject)
WITH c, prerequisites, required_by, s
OPTIONAL MATCH (a:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(c)
  WHERE a.grader = 'keystone'
RETURN c.id AS id,
       c.name AS name,
       c.description AS description,
       c.status AS status,
       c.dependents AS dependents,
       c.review_interval_days AS review_interval_days,
       c.last_correct_at AS last_correct_at,
       c.mastered_at AS mastered_at,
       c.slipped_at AS slipped_at,
       c.retired_at AS retired_at,
       max(a.answered_at) AS last_practiced_at,
       count(DISTINCT a) AS evidence_count,
       prerequisites,
       required_by,
       s.id AS subject_id,
       s.name AS subject_name
