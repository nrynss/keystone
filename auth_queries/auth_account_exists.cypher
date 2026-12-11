MATCH (a:Account {id: $account})
RETURN count(a) AS count
