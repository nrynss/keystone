// The grace window of a rotated refresh token: presented again within `$cutoff_s` of its
// rotation (a lost response, or two refreshes at once from one client), it rotates once more
// instead of counting as reuse, at most `$max_grace` times. Guarded: outside the window, or past
// the count, it returns no row and the caller revokes the family.
MATCH (t:RefreshToken {hash: $hash})
WHERE t.used = true AND t.used_s >= $cutoff_s AND t.graced < $max_grace
SET t.graced = t.graced + 1
RETURN t.hash AS hash, t.graced AS graced
