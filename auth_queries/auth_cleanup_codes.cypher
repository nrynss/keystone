// Codes are kept for an hour past their expiry, so a late second redemption is still seen as
// reuse (and revokes the family the first one produced).
MATCH (k:Code)
WHERE k.expires_s < $cutoff_s
DETACH DELETE k
RETURN count(k) AS deleted
