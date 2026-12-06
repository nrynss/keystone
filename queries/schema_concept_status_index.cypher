// Status filters: next to study, at risk, due for review.
CREATE INDEX concept_status IF NOT EXISTS FOR (c:Concept) ON (c.status)
