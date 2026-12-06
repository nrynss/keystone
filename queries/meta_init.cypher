// Creates the store's Meta node on first open; never changes an existing one.
// The embedding contract (model, dimension, metric, normalisation) and the student's
// timezone are fixed when the store is created. `seq` is the counter that orders
// answers and mastery changes (see record_answer). $now is UTC RFC 3339 with a Z, from Rust.
WITH 1 AS ok WHERE $now IS NOT NULL AND $timezone IS NOT NULL
MERGE (m:Meta {key: 'keystone'})
  ON CREATE SET m.schema_version = $schema_version,
                m.embedding_model = $embedding_model,
                m.embedding_dim = $embedding_dim,
                m.embedding_metric = $embedding_metric,
                m.embedding_normalized = $embedding_normalized,
                m.timezone = $timezone,
                m.seq = 0,
                m.created_at = datetime($now)
RETURN m.schema_version AS schema_version,
       m.embedding_model AS embedding_model,
       m.embedding_dim AS embedding_dim,
       m.embedding_metric AS embedding_metric,
       m.embedding_normalized AS embedding_normalized,
       m.timezone AS timezone,
       m.seq AS seq
