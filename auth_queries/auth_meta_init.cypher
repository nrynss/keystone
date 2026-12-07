// Creates the auth store's AuthMeta node on first open; never changes an existing one.
// Times in the auth store are integer Unix seconds (`*_s`), passed from Rust.
MERGE (m:AuthMeta {key: 'keystone-auth'})
  ON CREATE SET m.schema_version = $schema_version,
                m.created_s = $now_s
RETURN m.schema_version AS schema_version
