MATCH (g:Grant {id: $grant})
CREATE (g)-[:ISSUED]->(t:AccessToken {hash: $hash, created_s: $now_s, expires_s: $expires_s})
RETURN t.hash AS hash
