MATCH (a:Account)-[:SIGNED_IN]->(s:Session {hash: $hash})
RETURN a.id AS account, a.login AS login, s.expires_s AS expires_s
