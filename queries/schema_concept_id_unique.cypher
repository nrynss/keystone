// Concept ids are unique per store; the constraint owns the index used for id lookups.
CREATE CONSTRAINT concept_id_unique IF NOT EXISTS FOR (c:Concept) REQUIRE c.id IS UNIQUE
