// Recorded status transitions across the student, ordered as written.
MATCH (m:MasteryChange)-[:OF]->(c:Concept)
WHERE c.retired_at IS NULL
RETURN m.id AS id, m.seq AS seq, c.id AS concept_id, c.name AS name,
       m.from AS from, m.to AS to, m.at AS at, m.score AS score,
       m.distinct_questions AS distinct_questions, m.distinct_days AS distinct_days,
       m.spread_met AS spread_met, m.cooldown_until AS cooldown_until
ORDER BY seq
