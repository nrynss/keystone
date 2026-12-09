// Counts one wrong guess. Guarded: a code already at `$max_attempts` returns no row.
MATCH (e:EmailCode {account: $account})
WHERE e.attempts < $max_attempts
SET e.attempts = e.attempts + 1
RETURN e.attempts AS attempts
