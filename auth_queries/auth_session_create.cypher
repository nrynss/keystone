// A dashboard sign-in (the browser's session cookie).
MATCH (a:Account {id: $account})
CREATE (a)-[:SIGNED_IN]->(s:Session {hash: $hash,
                                      created_s: $now_s,
                                      seq: $seq,
                                      expires_s: $expires_s})
RETURN s.hash AS hash
