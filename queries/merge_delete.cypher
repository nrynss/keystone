MATCH (s:Concept {id: $source})
DELETE s
RETURN $source AS id
