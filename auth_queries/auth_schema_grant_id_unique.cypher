// A Grant is one token family: one consent, and every access and refresh token rotated from it.
CREATE CONSTRAINT auth_grant_id_unique IF NOT EXISTS FOR (g:Grant) REQUIRE g.id IS UNIQUE
