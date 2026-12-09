// A flow's pending email code. Expiry, the account and the attempt count are checked by the
// caller.
MATCH (e:EmailCode {flow: $flow})
RETURN e.flow AS flow, e.account AS account, e.hash AS hash, e.expires_s AS expires_s,
       e.attempts AS attempts
