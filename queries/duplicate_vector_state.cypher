// One snapshot for advisory duplicate matching. Rust rejects stale vectors before ranking.
MATCH (c:Concept)
WHERE c.retired_at IS NULL
RETURN c.id AS id, c.name AS name, c.description AS description,
       c.embedding_text AS embedding_text, c.embedding AS embedding
ORDER BY c.id
