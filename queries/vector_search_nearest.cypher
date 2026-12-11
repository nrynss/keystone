// The vector half of concept search: the $limit concepts nearest to $embedding (a list of $dim
// floats, made by the store's embedding model). An exact scan, not approximate. `score` is the
// index's cosine similarity mapped to 0..1, (1 + cos) / 2: 1 is the same direction, 0.5 is
// orthogonal. Concepts without a vector are not found here.
MATCH (c:Concept)
SEARCH c IN (VECTOR INDEX concept_embedding FOR vector($embedding, $dim, FLOAT32) LIMIT $limit)
  SCORE AS score
WHERE c.retired_at IS NULL
RETURN c.id AS id, c.name AS name, c.description AS description, c.status AS status, score
ORDER BY score DESC, id
