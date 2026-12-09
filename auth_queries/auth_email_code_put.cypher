// A flow's pending email sign-in code, written on every accepted code request: replaces the
// flow's earlier code (if any) and starts its attempts again. `flow` is a hash of the flow's
// cookie and `account` the `em-` id the code signs in to. Only a hash of the code is stored
// (bound to the flow's cookie, so it cannot be brute-forced from a copy of the store); for a
// request that sends no email it is a random hash no code matches. The address itself is not
// stored here, so an address that never completes a sign-in is never kept in the clear.
WITH 1 AS ok WHERE $flow IS NOT NULL AND $account IS NOT NULL AND $hash IS NOT NULL
  AND $expires_s IS NOT NULL AND $now_s IS NOT NULL
MERGE (e:EmailCode {flow: $flow})
SET e.account = $account,
    e.hash = $hash,
    e.created_s = $now_s,
    e.expires_s = $expires_s,
    e.attempts = 0
RETURN e.flow AS flow
