// Expired email sign-in codes.
MATCH (e:EmailCode)
WHERE e.expires_s < $now_s
DETACH DELETE e
RETURN count(e) AS deleted
