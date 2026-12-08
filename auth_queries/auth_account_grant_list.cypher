// An account's token families, newest first (`seq` orders those created in the same second). Past `Limits::grants_per_account` a new sign-in
// revokes the oldest (auth_grant_revoke_tokens, auth_grant_delete), so one account cannot grow
// the auth store without bound; a client whose grant goes becomes an unused client again.
MATCH (:Account {id: $account})-[:HOLDS]->(g:Grant)
RETURN g.id AS grant, g.created_s AS created_s
ORDER BY g.created_s DESC, g.seq DESC
