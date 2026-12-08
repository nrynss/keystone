// Expired dashboard sessions.
MATCH (s:Session)
WHERE s.expires_s < $now_s
DETACH DELETE s
RETURN count(s) AS deleted
