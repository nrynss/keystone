// Checks every stored Concept.dependents against a count made from scratch: returns one row per
// live concept whose stored count is wrong, and no rows when all are right. For judges and tests,
// run from the relate CLI; it is O(concepts^2) shortest-path searches, so it is not on any hot
// path.
// A missing or null stored count is reported too (n <> null is null, which would hide it).
// shortestPath, not a plain walk: an existence test with a visited set, no path enumeration.
// Retired concepts are excluded as endpoints (their stored counts are left as they were when
// retired, and no read shows them). Note: a path through a retired concept still counts here,
// while the dependents recompute (the write path) counts only the effective graph, so after
// retiring a concept in the middle of a chain this audit can disagree with the stored counts
// until the retired concept is restored; the recompute is authoritative.
MATCH (c:Concept)
WHERE c.retired_at IS NULL
OPTIONAL MATCH (d:Concept)
  WHERE d <> c AND d.retired_at IS NULL AND EXISTS { MATCH p = shortestPath((d)-[:REQUIRES*1..]->(c)) RETURN p } // walk-exempt: existential reachability check
WITH c, count(d) AS n
WHERE c.dependents IS NULL OR n <> c.dependents
RETURN c.id AS id, c.dependents AS stored, n AS actual
