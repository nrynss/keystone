// For grading only: never send this row to the chat before an answer is recorded.
MATCH (q:Question {id: $id})
RETURN q.id AS id, q.kind AS kind, q.key AS key
