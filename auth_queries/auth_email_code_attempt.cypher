// Counts one wrong guess at a flow's code. Guarded: a code already at `$max_attempts` returns
// no row.
MATCH (e:EmailCode {flow: $flow})
WHERE e.attempts < $max_attempts
SET e.attempts = e.attempts + 1
RETURN e.attempts AS attempts
