// One snapshot for advisory duplicate matching. Rust rejects stale vectors before ranking.
// subject_id is the candidate concept's subject (#59; null on a pre-subject store), so
// matches can stay inside the new concepts' subject.
MATCH (c:Concept)
WHERE c.retired_at IS NULL
OPTIONAL MATCH (c)-[:IN_SUBJECT]->(s:Subject)
RETURN c.id AS id, c.name AS name, c.description AS description,
       c.embedding_text AS embedding_text, c.embedding AS embedding,
       s.id AS subject_id
ORDER BY c.id
