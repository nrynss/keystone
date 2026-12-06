// One GraphClock node per store, keyed by `key` ('keystone'). Every concept-graph change bumps it.
CREATE CONSTRAINT graph_clock_key_unique IF NOT EXISTS FOR (g:GraphClock) REQUIRE g.key IS UNIQUE
