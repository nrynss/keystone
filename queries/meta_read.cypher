MATCH (m:Meta {key: 'keystone'})
RETURN m.schema_version AS schema_version,
       m.embedding_model AS embedding_model,
       m.embedding_dim AS embedding_dim,
       m.embedding_metric AS embedding_metric,
       m.embedding_normalized AS embedding_normalized,
       m.timezone AS timezone,
       m.seq AS seq
