// Evicts one registered client, only while it still holds no grant.
MATCH (c:Client {id: $id})
WHERE NOT EXISTS { MATCH (g:Grant) WHERE g.client = c.id }
DETACH DELETE c
RETURN count(c) AS deleted
