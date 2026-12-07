// Revoking a family, part 1: every access and refresh token of the grant.
MATCH (:Grant {id: $grant})-[:ISSUED]->(t)
DETACH DELETE t
RETURN count(t) AS deleted
