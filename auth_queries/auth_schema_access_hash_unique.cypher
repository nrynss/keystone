// Access tokens are stored as the SHA-256 of the token, never the token.
CREATE CONSTRAINT auth_access_hash_unique IF NOT EXISTS FOR (t:AccessToken) REQUIRE t.hash IS UNIQUE
