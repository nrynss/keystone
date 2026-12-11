// A short exact-answer question. $key_accepted are the accepted answers as written (shown when
// the key is revealed); $key_normalized are the same answers normalised by Rust
// (grade::normalize_short: trimmed, inner whitespace collapsed to one space, and lower-cased
// unless $key_case_sensitive), in the same order. An answer is correct when its normalised form
// is one of them.
// Refuses (no row, nothing written) for an unknown concept, a null field, no accepted answer,
// lists of different lengths, or an empty normalised answer. $now is UTC RFC 3339 with a Z.
// A null or empty $id is refused too; grade.rs checks ids further (grade::check_id).
MATCH (c:Concept {id: $concept_id})
WHERE c.retired_at IS NULL AND $now IS NOT NULL AND $prompt IS NOT NULL AND $id IS NOT NULL AND $id <> ''
  AND $key_accepted IS NOT NULL AND $key_normalized IS NOT NULL
  AND $key_case_sensitive IN [true, false]
  AND size($key_accepted) >= 1 AND size($key_normalized) = size($key_accepted)
  AND NOT '' IN $key_normalized
CREATE (q:Question {id: $id, kind: 'short_exact', prompt: $prompt,
                    created_at: datetime($now)})-[:TESTS]->(c)
CREATE (q)-[:HAS_KEY]->(:AnswerKey {kind: 'short_exact', accepted: $key_accepted,
                                    normalized: $key_normalized,
                                    case_sensitive: $key_case_sensitive,
                                    created_at: datetime($now)})
RETURN q.id AS id, q.kind AS kind, c.id AS concept_id
