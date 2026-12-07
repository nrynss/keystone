MATCH (a:Account)-[:HOLDS]->(g:Grant)-[:ISSUED]->(t:RefreshToken {hash: $hash})
RETURN t.hash AS hash, t.expires_s AS expires_s, t.used AS used, a.id AS account,
       a.login AS login, g.id AS grant, g.client AS client, g.resource AS resource,
       g.scope AS scope, g.tz AS tz, g.expires_s AS grant_expires_s
