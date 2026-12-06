// A question's key, only once the question has been answered: no row while it has no Answer
// (one store is one student, so any answer is this student's). submit_answer and record_answer
// return the key themselves after recording; this is for showing it again later.
// One column per key field; those of other kinds are null:
//   mcq key_choice; numeric key_value, key_tolerance; short_exact key_accepted,
//   key_case_sensitive; free_text key_rubric.
MATCH (q:Question {id: $id})-[:HAS_KEY]->(k:AnswerKey)
WHERE EXISTS { (:Answer)-[:ANSWERS]->(q) }
RETURN q.id AS id, q.kind AS kind,
       k.choice AS key_choice, k.value AS key_value, k.tolerance AS key_tolerance,
       k.accepted AS key_accepted, k.case_sensitive AS key_case_sensitive,
       k.rubric AS key_rubric
