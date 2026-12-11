// Earliest answer timestamp on a live (non-retired) concept: the start of the student's time
// on the subject for the spread gate. Answers to a retired concept's questions do not anchor
// it (the effective graph), so retiring the concept holding the earliest answer re-anchors the
// subject start at the earliest live answer; with no live answers the minimum is null. One
// row (null) when nothing matches.
MATCH (a:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(c:Concept)
WHERE c.retired_at IS NULL
RETURN min(a.answered_at) AS first_answered_at
