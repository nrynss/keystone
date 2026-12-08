// Rotation: marks a refresh token used. Guarded: an already used token returns no row. A used
// token is kept until it expires, so presenting it again is seen as reuse.
MATCH (t:RefreshToken {hash: $hash})
WHERE t.used = false
SET t.used = true,
    t.used_s = $now_s
RETURN t.hash AS hash
