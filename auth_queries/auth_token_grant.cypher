// The grant an access or refresh token belongs to (revocation, RFC 7009).
MATCH (g:Grant)-[:ISSUED]->(t)
WHERE t.hash = $hash AND (t:AccessToken OR t:RefreshToken)
RETURN g.id AS grant, g.client AS client
