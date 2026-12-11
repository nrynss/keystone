// Subject ids are unique per store; the constraint owns the index used for id lookups.
CREATE CONSTRAINT subject_id_unique IF NOT EXISTS FOR (s:Subject) REQUIRE s.id IS UNIQUE
