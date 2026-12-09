// The account an email sign-in maps to, created on the first completed sign-in. The id
// (`em-<hash>`) is derived from the normalised address; the address is kept (`email`, also the
// `login` label) so a deletion confirmation can be sent to it. Not linked to any GitHub account.
WITH 1 AS ok WHERE $account IS NOT NULL AND $email IS NOT NULL AND $now_s IS NOT NULL
MERGE (a:Account {id: $account})
  ON CREATE SET a.created_s = $now_s
SET a.email = $email,
    a.login = $email,
    a.seen_s = $now_s
RETURN a.id AS id, a.email AS email
