// Creates the store's Meta node on first open; never changes an existing one.
// The embedding contract (model, dimension) is fixed when the store is created.
MERGE (m:Meta {key: 'keystone'})
  ON CREATE SET m.schema_version = $schema_version,
                m.embedding_model = $embedding_model,
                m.embedding_dim = $embedding_dim,
                m.created_at = datetime()
RETURN m.schema_version AS schema_version,
       m.embedding_model AS embedding_model,
       m.embedding_dim AS embedding_dim
