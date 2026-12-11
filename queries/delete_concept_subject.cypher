// Remove a concept's IN_SUBJECT edge (#59): merge deletes the source node (a plain DELETE
// refuses a node with relationships, which is what stops a merge silently dropping an
// edge kind it does not move), so the subject edge — the one edge it does not move — is
// removed explicitly first. Zero rows when the concept has no subject.
MATCH (c:Concept {id: $concept_id})-[e:IN_SUBJECT]->(s:Subject)
DELETE e
RETURN c.id AS concept_id, s.id AS subject_id
