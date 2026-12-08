// A client registered through Dynamic Client Registration (RFC 7591). Public clients only
// (`token_endpoint_auth_method` none), so there is no secret to store.
CREATE (c:Client {id: $id,
                  name: $name,
                  redirect_uris: $redirect_uris,
                  kind: $kind,
                  created_s: $now_s,
                  seq: $seq})
RETURN c.id AS id
