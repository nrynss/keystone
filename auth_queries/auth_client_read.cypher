MATCH (c:Client {id: $id})
RETURN c.id AS id, c.name AS name, c.redirect_uris AS redirect_uris, c.kind AS kind
