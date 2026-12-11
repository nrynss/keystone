// How many questions test live concepts of one subject (progress counts for a subject).
MATCH (q:Question)-[:TESTS]->(c:Concept)-[:IN_SUBJECT]->(s:Subject {id: $subject_id})
WHERE c.retired_at IS NULL
RETURN count(q) AS questions
