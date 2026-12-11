MATCH (s:Concept {id: $source})-[r:RELATED_TO]->(c:Concept), (t:Concept {id: $target})
WHERE c <> t
WITH r, c, t, c.retired_at IS NULL AS live,
     EXISTS { (t)-[:RELATED_TO]->(c) } OR EXISTS { (c)-[:RELATED_TO]->(t) } AS existed
FOREACH (x IN CASE WHEN live AND NOT existed AND t.id < c.id THEN [1] ELSE [] END | CREATE (t)-[:RELATED_TO]->(c))
FOREACH (x IN CASE WHEN live AND NOT existed AND t.id > c.id THEN [1] ELSE [] END | CREATE (c)-[:RELATED_TO]->(t))
DELETE r
RETURN c.id AS id
