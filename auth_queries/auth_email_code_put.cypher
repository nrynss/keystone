// An email sign-in code: replaces any earlier code for the same address. Only a hash of the
// code is stored (bound to the sign-in flow's secret cookie, so it cannot be brute-forced from a
// copy of the store); `attempts` counts wrong guesses. The address itself is not stored here, so
// an address that never completes a sign-in is never kept in the clear.
WITH 1 AS ok WHERE $account IS NOT NULL AND $hash IS NOT NULL AND $expires_s IS NOT NULL
  AND $now_s IS NOT NULL
MERGE (e:EmailCode {account: $account})
SET e.hash = $hash,
    e.created_s = $now_s,
    e.expires_s = $expires_s,
    e.attempts = 0
RETURN e.account AS account
