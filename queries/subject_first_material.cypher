// Migration (#59): the title of the material of the earliest-created concept (ties by
// concept id) that has a material. That title names the default subject a pre-subject
// store migrates to. Zero rows when no concept has a material.
MATCH (c:Concept)-[:FROM_MATERIAL]->(m:Material)
RETURN m.title AS title
ORDER BY c.created_at ASC, c.id ASC
LIMIT 1
