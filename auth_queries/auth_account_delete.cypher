MATCH (a:Account {id: $account})
DETACH DELETE a
RETURN count(a) AS deleted
