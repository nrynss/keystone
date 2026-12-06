// Status changes of one concept with their evidence, oldest first (by seq, so changes that
// share a timestamp keep the order they were written in).
MATCH (m:MasteryChange)-[:OF]->(c:Concept {id: $id})
OPTIONAL MATCH (m)-[:EVIDENCE]->(a:Answer)
WITH m, collect(a.id) AS evidence
RETURN m.id AS id, m.seq AS seq, m.from AS from, m.to AS to, m.at AS at, m.reason AS reason,
       m.score AS score, m.distinct_questions AS distinct_questions,
       m.distinct_days AS distinct_days, m.spread_met AS spread_met,
       m.cooldown_until AS cooldown_until, evidence
ORDER BY seq
