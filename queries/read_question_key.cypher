// For grading only: never send this row to the chat before an answer is recorded.
// The only query that reaches AnswerKey.
MATCH (q:Question {id: $id})-[:HAS_KEY]->(k:AnswerKey)
RETURN q.id AS id, q.kind AS kind, k.key AS key
