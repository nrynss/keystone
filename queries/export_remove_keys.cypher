OPTIONAL MATCH ()-[r:HAS_KEY]->()
WITH collect(r) AS links
FOREACH (r IN links | DELETE r)
WITH 1 AS keep_going
OPTIONAL MATCH (k:AnswerKey)
WITH collect(k) AS keys
FOREACH (k IN keys | DETACH DELETE k)
MATCH (m:Meta {key: 'keystone'})
SET m.keys_removed = true
RETURN m.keys_removed AS keys_removed
