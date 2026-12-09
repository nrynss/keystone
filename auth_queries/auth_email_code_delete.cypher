// Ends an email code: used once (single use), or burned after its last wrong guess.
MATCH (e:EmailCode {account: $account})
DETACH DELETE e
RETURN count(e) AS deleted
