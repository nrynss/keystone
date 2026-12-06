// Every concept with the text its stored vector was made from (`embedding_text`, null if none)
// and whether it has a vector. embed::sync_embeddings compares `embedding_text` with the text it
// would embed now (built in Rust from name and description), so concepts added without a
// vector (graph::add_concepts alone) or renamed by update_concept are all found the same way.
MATCH (c:Concept)
RETURN c.id AS id, c.name AS name, c.description AS description,
       c.embedding_text AS embedding_text, c.embedding IS NOT NULL AS embedded
ORDER BY c.id
