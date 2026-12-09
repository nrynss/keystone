// Ends a flow's email code: used once (single use), or burned after its last wrong guess.
MATCH (e:EmailCode {flow: $flow})
DETACH DELETE e
RETURN count(e) AS deleted
