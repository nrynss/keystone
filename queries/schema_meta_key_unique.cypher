// One Meta node per store, keyed by `key` ('keystone').
CREATE CONSTRAINT meta_key_unique IF NOT EXISTS FOR (m:Meta) REQUIRE m.key IS UNIQUE
