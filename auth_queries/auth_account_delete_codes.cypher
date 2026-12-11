// Remove unredeemed OAuth codes and pending email codes for this account.
MATCH (c:Code {account: $account})
DETACH DELETE c
RETURN count(c) AS deleted
