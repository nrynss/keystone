// Keyword half of hybrid recall (the vector half is added with embeddings, T5.2).
CREATE FULLTEXT INDEX concept_text IF NOT EXISTS FOR (c:Concept) ON EACH [c.name, c.description]
