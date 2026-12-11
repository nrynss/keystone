// The account a GitHub sign-in maps to. The id (`gh-<GitHub user id>`) and the numeric
// GitHub id are fixed when the account is first seen; the login can change on GitHub, so it is
// only a label, refreshed on every sign-in. The profile name (`$name`, sanitised by the caller;
// null when GitHub gives none, or on an account created before names were stored) is likewise a
// label only, refreshed every sign-in, shown to the person themselves and never an identifier.
WITH 1 AS ok WHERE $account IS NOT NULL AND $github_id IS NOT NULL AND $now_s IS NOT NULL
MERGE (a:Account {id: $account})
  ON CREATE SET a.github_id = $github_id,
                a.created_s = $now_s
SET a.login = $login,
    a.name = $name,
    a.seen_s = $now_s
RETURN a.id AS id, a.github_id AS github_id
