// One layer of the dependents walk: the concepts that directly require a concept in $frontier,
// one row per edge (`via` is the frontier concept that `id` requires). The reverse of
// prerequisite_layer, driven from Rust the same way (graph_walk), never as a variable-length
// pattern. Used to recompute Concept.dependents and to list what rests on a concept.
UNWIND $frontier AS fid
MATCH (c:Concept {id: fid})<-[:REQUIRES]-(d:Concept)
WHERE c.retired_at IS NULL AND d.retired_at IS NULL
RETURN d.id AS id, d.name AS name, d.status AS status, c.id AS via
ORDER BY id, via
