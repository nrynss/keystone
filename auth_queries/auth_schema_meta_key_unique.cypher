// One AuthMeta node per auth store, keyed by `key` ('keystone-auth').
CREATE CONSTRAINT auth_meta_key_unique IF NOT EXISTS FOR (m:AuthMeta) REQUIRE m.key IS UNIQUE
