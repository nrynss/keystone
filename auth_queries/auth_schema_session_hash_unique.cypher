// Dashboard sessions are stored as the SHA-256 of the cookie value, never the value.
CREATE CONSTRAINT auth_session_hash_unique IF NOT EXISTS FOR (s:Session) REQUIRE s.hash IS UNIQUE
