// The stored size and similarity of the concept vector index (no row: the index is missing).
// The similarity comes back upper case ('COSINE').
SHOW VECTOR INDEXES YIELD name, options
WHERE name = 'concept_embedding'
RETURN options.indexConfig.`vector.dimensions` AS dim,
       options.indexConfig.`vector.similarity_function` AS metric
