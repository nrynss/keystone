// Mastered concepts that transitively depend on a slipped prerequisite (bounded to depth 12
// for direct Relate CLI use; Rust's `study::at_risk` uses polynomial layer walks with no
// depth cap).
MATCH (m:Concept {status: 'mastered'})-[:REQUIRES*1..12]->(s:Concept {status: 'slipped'})
RETURN DISTINCT m.id AS concept_id, m.name AS concept_name, m.dependents AS dependents,
       s.id AS slipped_id, s.name AS slipped_name, s.slipped_at AS slipped_at
ORDER BY dependents DESC, concept_id, slipped_id
