// The keyword half of concept search, over the full-text index on name and description
// (schema_concept_fulltext). $text must be plain terms: embed::search_concepts strips operators,
// quotes and field prefixes first, because the full-text parser rejects them. `score` is raw
// BM25, comparable only within one query.
MATCH (c:Concept)
SEARCH c IN (FULLTEXT INDEX concept_text FOR $text LIMIT $limit) SCORE AS score
WHERE c.retired_at IS NULL
RETURN c.id AS id, c.name AS name, c.description AS description, c.status AS status, score
ORDER BY score DESC, id
