// Revoking a family, part 2: the grant itself (after auth_grant_revoke_tokens).
MATCH (g:Grant {id: $grant})
DETACH DELETE g
RETURN count(g) AS deleted
