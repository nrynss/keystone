// What an access token grants: the account, the client, the audience and the zone for a new
// store. Expiry is checked by the caller.
MATCH (a:Account)-[:HOLDS]->(g:Grant)-[:ISSUED]->(t:AccessToken {hash: $hash})
RETURN t.hash AS hash, t.expires_s AS expires_s, a.id AS account, a.login AS login,
       g.id AS grant, g.client AS client, g.resource AS resource, g.scope AS scope, g.tz AS tz,
       g.expires_s AS grant_expires_s
