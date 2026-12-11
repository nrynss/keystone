// Frontier concepts ready to study: not mastered, with every direct prerequisite mastered.
// Ordered by urgency (slipped, due, other), transitive dependents descending, longest-since
// Keystone practice (never-practiced after practiced), and id ascending.
// Parameter-free read query; safe to paste directly into the relate CLI.
MATCH (c:Concept)
WHERE c.status <> 'mastered' AND c.retired_at IS NULL
OPTIONAL MATCH (c)-[:REQUIRES]->(p:Concept)
  WHERE p.retired_at IS NULL
WITH c, collect(p) AS prereqs
WHERE all(p IN prereqs WHERE p.status = 'mastered')
OPTIONAL MATCH (a:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(c)
  WHERE a.grader = 'keystone'
WITH c, max(a.answered_at) AS last_practiced_at, count(DISTINCT a) AS evidence_count
ORDER BY CASE c.status WHEN 'slipped' THEN 0 WHEN 'due' THEN 1 ELSE 2 END ASC,
         c.dependents DESC,
         CASE WHEN last_practiced_at IS NULL THEN 1 ELSE 0 END ASC,
         last_practiced_at ASC,
         c.id ASC
RETURN c.id AS id,
       c.name AS name,
       c.status AS status,
       c.dependents AS dependents,
       c.last_correct_at AS last_correct_at,
       c.slipped_at AS slipped_at,
       c.review_interval_days AS review_interval_days,
       last_practiced_at,
       evidence_count
