// Expired refresh tokens, used or not.
MATCH (t:RefreshToken)
WHERE t.expires_s < $now_s
DETACH DELETE t
RETURN count(t) AS deleted
