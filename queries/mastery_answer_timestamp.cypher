// Timestamp of one stored Answer, used when evaluating a concept after a non-evidence answer.
MATCH (a:Answer {id: $id})
RETURN a.answered_at AS answered_at
