// Stores concept vectors: $rows is a list of {id, name, description, text, embedding}.
// Guards (a refused row writes nothing and returns no row):
// - the store's Meta contract must be the one the vectors were made with ($model, $dim, $metric,
//   $normalized), so no caller can write another model's vectors into this file;
// - `vector(r.embedding, $dim, FLOAT32)` fails the statement if a vector has the wrong length;
// - the concept must still have the name and description the vector was made from, so a rename
//   that lands between the read and this write leaves the concept stale for the next sync
//   instead of storing a vector of the old text.
// Returns one row per concept written.
MATCH (m:Meta {key: 'keystone'})
WHERE m.embedding_model = $model AND m.embedding_dim = $dim
  AND m.embedding_metric = $metric AND m.embedding_normalized = $normalized
UNWIND $rows AS r
MATCH (c:Concept {id: r.id})
WHERE c.name = r.name AND c.description = r.description
SET c.embedding = vector(r.embedding, $dim, FLOAT32),
    c.embedding_text = r.text
RETURN c.id AS id
