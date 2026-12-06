MERGE (m:Material {id: $id})
  ON CREATE SET m.title = $title,
                m.source = $source,
                m.added_at = datetime($now)
RETURN m.id AS id, m.title AS title
