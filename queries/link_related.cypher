MATCH (a:Concept {id: $from}), (b:Concept {id: $to})
WHERE a <> b AND a.retired_at IS NULL AND b.retired_at IS NULL
WITH a, b, EXISTS { (a)-[:RELATED_TO]->(b) } OR EXISTS { (b)-[:RELATED_TO]->(a) } AS existed
FOREACH (x IN CASE WHEN existed THEN [] ELSE [1] END | CREATE (a)-[:RELATED_TO]->(b))
RETURN NOT existed AS created
