// One pending email sign-in code per sign-in flow, keyed by the hash of the flow's cookie: a
// flow can only ever replace, guess at or burn its own code, never another flow's.
CREATE CONSTRAINT auth_email_code_flow_unique IF NOT EXISTS FOR (e:EmailCode) REQUIRE e.flow IS UNIQUE
