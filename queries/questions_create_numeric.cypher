// A numeric question: correct when |answer - $key_value| <= $key_tolerance (absolute, inclusive;
// see submit_answer for the rounding allowance). Both are floats.
// Refuses (no row, nothing written) for an unknown concept, a null field, a value that is NaN or
// infinite, or a tolerance that is negative, NaN or infinite (a NaN or infinite number fails
// `abs(x) <= max float`). $now is UTC RFC 3339 with a Z.
// A null or empty $id is refused too; grade.rs checks ids further (grade::check_id).
MATCH (c:Concept {id: $concept_id})
WHERE c.retired_at IS NULL AND $now IS NOT NULL AND $prompt IS NOT NULL AND $id IS NOT NULL AND $id <> ''
  AND abs($key_value) <= 1.7976931348623157e308
  AND $key_tolerance >= 0.0 AND $key_tolerance <= 1.7976931348623157e308
CREATE (q:Question {id: $id, kind: 'numeric', prompt: $prompt,
                    created_at: datetime($now)})-[:TESTS]->(c)
CREATE (q)-[:HAS_KEY]->(:AnswerKey {kind: 'numeric', value: toFloat($key_value),
                                    tolerance: toFloat($key_tolerance),
                                    created_at: datetime($now)})
RETURN q.id AS id, q.kind AS kind, c.id AS concept_id
