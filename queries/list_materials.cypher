// Every material's id and stored title, ordered by id. Rust maps titles back to the ids a
// batch names, in the batch's own order (the omitted-subject default name, #59).
MATCH (m:Material)
RETURN m.id AS id, m.title AS title
ORDER BY m.id
