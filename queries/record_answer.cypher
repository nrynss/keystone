// Records one answer as given. Grading happens before this call; `grader` is 'keystone' or 'model',
// and `correct` may be null for ungraded free text.
MATCH (q:Question {id: $question_id})
CREATE (a:Answer {id: $id, verbatim: $verbatim, correct: $correct, grader: $grader,
                  answered_at: datetime($answered_at)})-[:ANSWERS]->(q)
RETURN a.id AS id, q.id AS question_id, a.correct AS correct
