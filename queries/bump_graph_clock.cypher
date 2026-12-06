// The first write of every concept-graph change (src/graph.rs). Relate's snapshot isolation
// only refuses two transactions that write the same node or relationship, so two changes that
// touch different concepts would both commit, each having recomputed dependents (or checked for
// cycles) on a snapshot without the other's edge. Both writing this one node makes the second
// commit fail with a conflict; graph.rs retries it on a fresh snapshot.
MATCH (g:GraphClock {key: 'keystone'})
SET g.version = g.version + 1
RETURN g.version AS version
