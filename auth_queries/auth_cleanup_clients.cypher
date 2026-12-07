// Registered clients that never got (or no longer hold) a grant, an hour (`Limits::unused_client_s`)
// after registration. claude.ai registers a new client for every fresh connection, so these add up.
MATCH (c:Client)
WHERE c.created_s < $cutoff_s AND NOT EXISTS { MATCH (g:Grant) WHERE g.client = c.id }
DETACH DELETE c
RETURN count(c) AS deleted
