// A token family for one account and one client, bound to one resource (the audience).
MATCH (a:Account {id: $account})
CREATE (a)-[:HOLDS]->(g:Grant {id: $id,
                               client: $client,
                               resource: $resource,
                               scope: $scope,
                               tz: $tz,
                               created_s: $now_s,
                               seq: $seq,
                               expires_s: $expires_s})
RETURN g.id AS id
