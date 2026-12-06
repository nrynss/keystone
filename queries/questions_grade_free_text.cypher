// The model's grade for a free-text answer recorded by record_answer. Set once: a graded
// answer keeps its grade. The answer stays grader 'model' and stays out of mastery evidence.
// Refuses (no row, nothing written) for an unknown answer, an answer that is not a model-graded
// free-text answer, an answer already graded, a $correct that is not a boolean, or a null $now.
// $now is UTC RFC 3339 with a Z, stored as graded_at.
MATCH (a:Answer {id: $answer_id})-[:ANSWERS]->(q:Question)
WHERE $now IS NOT NULL AND $correct IN [true, false]
  AND a.grader = 'model' AND q.kind = 'free_text' AND a.correct IS NULL
SET a.correct = $correct, a.graded_at = datetime($now)
RETURN a.id AS id, q.id AS question_id, a.correct AS correct, a.grader AS grader
