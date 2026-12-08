// Client.id is a registered client id (`kc_...`) or a Client ID Metadata Document URL.
CREATE CONSTRAINT auth_client_id_unique IF NOT EXISTS FOR (c:Client) REQUIRE c.id IS UNIQUE
