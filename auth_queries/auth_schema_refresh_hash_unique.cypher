// Refresh tokens are stored as the SHA-256 of the token, never the token.
CREATE CONSTRAINT auth_refresh_hash_unique IF NOT EXISTS FOR (t:RefreshToken) REQUIRE t.hash IS UNIQUE
