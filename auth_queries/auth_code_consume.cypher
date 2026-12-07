// Marks a code used. Guarded: an already used code returns no row (NotApplied).
MATCH (k:Code {hash: $hash})
WHERE k.used = false
SET k.used = true,
    k.grant = $grant
RETURN k.hash AS hash
