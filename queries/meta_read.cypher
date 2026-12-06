MATCH (m:Meta {key: 'keystone'})
RETURN m.schema_version AS schema_version,
       m.embedding_model AS embedding_model,
       m.embedding_dim AS embedding_dim
