MATCH (s:Session {hash: $hash})
DETACH DELETE s
RETURN count(s) AS deleted
