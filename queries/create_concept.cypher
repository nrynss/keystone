// Idempotent on id: a repeat keeps the existing concept and its status.
MERGE (c:Concept {id: $id})
  ON CREATE SET c.name = $name,
                c.description = $description,
                c.status = 'not_started',
                c.dependents = 0,
                c.created_at = datetime($now)
RETURN c.id AS id, c.name AS name, c.status AS status
