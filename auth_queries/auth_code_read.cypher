MATCH (k:Code {hash: $hash})
RETURN k.hash AS hash, k.client AS client, k.redirect_uri AS redirect_uri,
       k.challenge AS challenge, k.resource AS resource, k.scope AS scope,
       k.account AS account, k.tz AS tz, k.expires_s AS expires_s, k.used AS used,
       k.grant AS grant
