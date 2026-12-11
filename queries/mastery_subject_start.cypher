// Earliest answer timestamp on a live (non-retired) concept of one subject: the start of
// the student's time on that subject, for the spread gate (#59). $subject_id null means
// every subject (the pre-#59 store-wide start, still the fallback for a concept with no
// IN_SUBJECT edge on a read-only-opened old store). Answers to a retired concept's
// questions do not anchor its subject start (the effective graph), so retiring the concept
// holding the earliest answer re-anchors the start; with no live answers the minimum is
// null. One row (null) when nothing matches.
MATCH (a:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(c:Concept)
WHERE c.retired_at IS NULL
  AND ($subject_id IS NULL OR EXISTS { (c)-[:IN_SUBJECT]->(:Subject {id: $subject_id}) })
RETURN min(a.answered_at) AS first_answered_at
