// The pending email code of an account. Expiry and the attempt count are checked by the caller.
MATCH (e:EmailCode {account: $account})
RETURN e.account AS account, e.hash AS hash, e.expires_s AS expires_s, e.attempts AS attempts
