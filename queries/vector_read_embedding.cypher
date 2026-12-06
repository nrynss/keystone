// One concept's stored vector (a VECTOR<FLOAT32>(dim), or null) and the text it was made from.
MATCH (c:Concept {id: $id})
RETURN c.embedding AS embedding, c.embedding_text AS embedding_text
