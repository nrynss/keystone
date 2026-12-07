// A client known by its Client ID Metadata Document: created on first use, refreshed from the
// (cached) document on each use.
WITH 1 AS ok WHERE $id IS NOT NULL AND $now_s IS NOT NULL
MERGE (c:Client {id: $id})
  ON CREATE SET c.created_s = $now_s
SET c.name = $name,
    c.redirect_uris = $redirect_uris,
    c.kind = $kind
RETURN c.id AS id
