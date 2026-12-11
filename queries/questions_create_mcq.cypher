// A multiple-choice question. $choice_ids are the option ids the student answers with (unique,
// at least two), $choices the option texts in the same order, $key_choice the one correct id.
// The key lives on a separate AnswerKey node, so no query that returns a Question (or follows
// TESTS/ANSWERS) can reach it (see docs/graph-model.md, "Questions and grading").
// Refuses (no row, nothing written) for an unknown concept, a null field, fewer than two
// options, texts that do not match the ids one to one, a repeated id, or a key that is not one
// of the ids. $now is UTC RFC 3339 with a Z. Option ids are checked further in Rust
// (grade::create_question): 1 to 32 characters of a-z, 0-9, '-', '_'.
// A null or empty $id is refused too; grade.rs checks ids further (grade::check_id).
MATCH (c:Concept {id: $concept_id})
WHERE c.retired_at IS NULL AND $now IS NOT NULL AND $prompt IS NOT NULL AND $id IS NOT NULL AND $id <> ''
  AND $choice_ids IS NOT NULL AND $choices IS NOT NULL AND $key_choice IS NOT NULL
  AND size($choice_ids) >= 2 AND size($choices) = size($choice_ids)
  AND ALL(x IN $choice_ids WHERE size([y IN $choice_ids WHERE y = x]) = 1)
  AND $key_choice IN $choice_ids
CREATE (q:Question {id: $id, kind: 'mcq', prompt: $prompt, choice_ids: $choice_ids,
                    choices: $choices, created_at: datetime($now)})-[:TESTS]->(c)
CREATE (q)-[:HAS_KEY]->(:AnswerKey {kind: 'mcq', choice: $key_choice, created_at: datetime($now)})
RETURN q.id AS id, q.kind AS kind, c.id AS concept_id
