MATCH (c:EmailCode {account: $account})
DETACH DELETE c
RETURN count(c) AS deleted
