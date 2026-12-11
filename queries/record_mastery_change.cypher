// Moves a concept to status $to and writes the MasteryChange that explains it, linked to the
// concept and to each evidence Answer named in $evidence that answers a question TESTing this
// same concept and was graded by Keystone. Evidence ids that are unknown, belong to another
// concept, or name a model-graded (free-text) answer, which is never mastery evidence, are
// skipped; `linked` is how many were linked.
// Refuses (no row, nothing written) for an unknown concept, a $to that is not a status, or a
// null $at or $score fields. $at and $cooldown_until are UTC RFC 3339 with a Z ($cooldown_until
// may be null). The fields beyond reason are the ladder's inputs (T2.2, T2.3): score,
// distinct_questions, distinct_days, spread_met, cooldown_until.
MATCH (c:Concept {id: $concept_id}), (meta:Meta {key: 'keystone'})
WHERE c.retired_at IS NULL AND $at IS NOT NULL
  AND $to IN ['not_started', 'seen', 'practising', 'mastered', 'slipped', 'due']
  AND $score IS NOT NULL AND $distinct_questions IS NOT NULL
  AND $distinct_days IS NOT NULL AND $spread_met IS NOT NULL
WITH c, meta, meta.seq + 1 AS n
SET meta.seq = n
CREATE (m:MasteryChange {id: $id, from: c.status, to: $to, at: datetime($at), reason: $reason,
                         score: $score, distinct_questions: $distinct_questions,
                         distinct_days: $distinct_days, spread_met: $spread_met,
                         cooldown_until: CASE WHEN $cooldown_until IS NULL THEN null
                                              ELSE datetime($cooldown_until) END,
                         seq: n})-[:OF]->(c)
SET c.status = $to
WITH m, c
OPTIONAL MATCH (a:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(c)
  WHERE a.id IN $evidence AND a.grader = 'keystone'
FOREACH (x IN CASE WHEN a IS NULL THEN [] ELSE [a] END | CREATE (m)-[:EVIDENCE]->(x))
WITH m, count(a) AS linked
RETURN m.id AS id, m.from AS from, m.to AS to, linked
