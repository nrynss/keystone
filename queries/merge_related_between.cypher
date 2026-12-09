MATCH (s:Concept {id: $source})-[r:RELATED_TO]-(t:Concept {id: $target})
DELETE r
RETURN $source AS id
