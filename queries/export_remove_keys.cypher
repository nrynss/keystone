// Prepares an exported copy of a guide (`export::without_keys` runs this on the clone, never on
// the source). Two removals:
// 1. Retired concepts are left out entirely: the concept, its questions, the answers to them and
//    its MasteryChange history (a retired topic is a mistake the recipient should not inherit;
//    the source store keeps everything). Dependents counts are recomputed by the caller after
//    this statement, over what remains.
// 2. Every answer key, as before.
OPTIONAL MATCH (a:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(rc:Concept)
WHERE rc.retired_at IS NOT NULL
WITH collect(DISTINCT a) AS retired_answers
FOREACH (a IN retired_answers | DETACH DELETE a)
OPTIONAL MATCH (m:MasteryChange)-[:OF]->(rc2:Concept)
WHERE rc2.retired_at IS NOT NULL
WITH collect(DISTINCT m) AS retired_history
FOREACH (m IN retired_history | DETACH DELETE m)
OPTIONAL MATCH (q:Question)-[:TESTS]->(rc3:Concept)
WHERE rc3.retired_at IS NOT NULL
WITH collect(DISTINCT q) AS retired_questions
FOREACH (q IN retired_questions | DETACH DELETE q)
OPTIONAL MATCH (rc4:Concept)
WHERE rc4.retired_at IS NOT NULL
WITH collect(DISTINCT rc4) AS retired_concepts
FOREACH (c IN retired_concepts | DETACH DELETE c)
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
