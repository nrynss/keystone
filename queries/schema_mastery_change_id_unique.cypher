CREATE CONSTRAINT mastery_change_id_unique IF NOT EXISTS FOR (m:MasteryChange) REQUIRE m.id IS UNIQUE
