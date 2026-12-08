// Expired access tokens.
MATCH (t:AccessToken)
WHERE t.expires_s < $now_s
DETACH DELETE t
RETURN count(t) AS deleted
