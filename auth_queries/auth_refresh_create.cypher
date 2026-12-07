MATCH (g:Grant {id: $grant})
CREATE (g)-[:ISSUED]->(t:RefreshToken {hash: $hash,
                                       created_s: $now_s,
                                       expires_s: $expires_s,
                                       used: false})
RETURN t.hash AS hash
