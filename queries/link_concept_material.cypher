// The concept was extracted from this material.
MATCH (c:Concept {id: $concept_id}), (m:Material {id: $material_id})
WHERE c.retired_at IS NULL
MERGE (c)-[:FROM_MATERIAL]->(m)
RETURN c.id AS concept_id, m.id AS material_id
