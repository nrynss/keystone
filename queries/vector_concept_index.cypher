// The vector half of concept search: an index on Concept.embedding, sized from the store's Meta
// node ($dim = Meta.embedding_dim, $metric = Meta.embedding_metric). Run by schema::apply after
// meta_init, with the stored contract, never the caller's.
// IF NOT EXISTS matches by name only: an index of another size under this name is kept as it is,
// so schema::apply reads it back (vector_index_config) and refuses a mismatch.
CREATE VECTOR INDEX concept_embedding IF NOT EXISTS FOR (c:Concept) ON c.embedding
OPTIONS {indexConfig: {`vector.dimensions`: $dim, `vector.similarity_function`: $metric}}
