// Authorization codes are stored as the SHA-256 of the code, never the code.
CREATE CONSTRAINT auth_code_hash_unique IF NOT EXISTS FOR (k:Code) REQUIRE k.hash IS UNIQUE
