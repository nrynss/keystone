// Earliest answer timestamp across the store: the start of the student's time on the subject.
MATCH (a:Answer)
RETURN min(a.answered_at) AS first_answered_at
