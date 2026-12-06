// Creates the store's GraphClock node on first open; never changes an existing one.
// It is separate from Meta on purpose: Meta.seq is bumped by every answer, and answers must not
// conflict with concept-graph changes.
MERGE (g:GraphClock {key: 'keystone'})
  ON CREATE SET g.version = 0
RETURN g.version AS version
