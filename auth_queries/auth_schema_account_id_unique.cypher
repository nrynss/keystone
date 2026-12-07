// Account.id is the store id the account maps to (`gh-<GitHub user id>`).
CREATE CONSTRAINT auth_account_id_unique IF NOT EXISTS FOR (a:Account) REQUIRE a.id IS UNIQUE
