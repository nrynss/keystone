// Frontier concepts ready to study: not mastered, with every direct prerequisite mastered.
// Ordered by urgency (slipped, due, other), transitive dependents descending, longest-since
// Keystone practice (never-practiced after practiced), and id ascending.
// Read-only projection; $due contains elapsed mastered concept ids.
// $subject_id null lists every subject; otherwise only that subject's concepts (#59).
MATCH (c:Concept)
WHERE (c.status <> 'mastered' OR c.id IN $due) AND c.retired_at IS NULL
OPTIONAL MATCH (c)-[:IN_SUBJECT]->(s:Subject)
WITH c, s
WHERE $subject_id IS NULL OR s.id = $subject_id
OPTIONAL MATCH (c)-[:REQUIRES]->(p:Concept)
  WHERE p.retired_at IS NULL
WITH c, s, collect(p) AS prereqs
WHERE all(p IN prereqs WHERE p.status = 'mastered' AND NOT p.id IN $due)
OPTIONAL MATCH (a:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(c)
  WHERE a.grader = 'keystone'
WITH c, s, max(a.answered_at) AS last_practiced_at, count(DISTINCT a) AS evidence_count
ORDER BY CASE WHEN c.status = 'slipped' THEN 0 WHEN c.status = 'due' OR c.id IN $due THEN 1 ELSE 2 END ASC,
         c.dependents DESC,
         CASE WHEN last_practiced_at IS NULL THEN 1 ELSE 0 END ASC,
         last_practiced_at ASC,
         c.id ASC
RETURN c.id AS id,
       c.name AS name,
       CASE WHEN c.id IN $due THEN 'due' ELSE c.status END AS status,
       c.dependents AS dependents,
       c.last_correct_at AS last_correct_at,
       c.slipped_at AS slipped_at,
       c.review_interval_days AS review_interval_days,
       last_practiced_at,
       evidence_count,
       s.id AS subject_id,
       s.name AS subject_name
