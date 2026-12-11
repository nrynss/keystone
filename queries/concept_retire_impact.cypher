// What retiring one concept would affect, counted over the stored graph (retired or not, so the
// counts are the same before and after retiring): the concept's status and stored dependents,
// how many questions TEST it and how many answers answer those questions. No row for an unknown
// id. `graph::retire_impact` adds the transitive dependents (a layer walk) to this.
MATCH (c:Concept {id: $id})
OPTIONAL MATCH (q:Question)-[:TESTS]->(c)
WITH c, count(DISTINCT q) AS questions
OPTIONAL MATCH (a:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(c)
RETURN c.id AS id, c.name AS name, c.status AS status, c.retired_at AS retired_at,
       c.dependents AS dependents, questions, count(DISTINCT a) AS answers
