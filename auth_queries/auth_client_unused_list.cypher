// Registered (DCR) clients that hold no grant yet, oldest first: the ones a new registration
// may evict when they are at their cap. `seq` orders clients registered in the same second.
MATCH (c:Client)
WHERE c.kind = 'dcr' AND NOT EXISTS { MATCH (g:Grant) WHERE g.client = c.id }
RETURN c.id AS id, c.created_s AS created_s
ORDER BY c.created_s, c.seq, c.id
