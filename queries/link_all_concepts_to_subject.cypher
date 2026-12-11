// Migration (#59): link every concept that has no subject yet (live or retired) to the one
// subject. Runs only when the store has no Subject nodes at all.
MATCH (c:Concept), (s:Subject {id: $subject_id})
WHERE NOT EXISTS { (c)-[:IN_SUBJECT]->(:Subject) }
MERGE (c)-[:IN_SUBJECT]->(s)
RETURN count(c) AS linked
