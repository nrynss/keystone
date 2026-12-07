// Grants past their absolute lifetime, or with no refresh token left (the family can no longer
// be refreshed). Each is then revoked like a family (auth_grant_revoke_tokens, auth_grant_delete).
MATCH (g:Grant)
WHERE g.expires_s < $now_s OR NOT EXISTS { MATCH (g)-[:ISSUED]->(:RefreshToken) }
RETURN g.id AS grant
