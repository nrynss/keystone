// An authorization code, single-use and short-lived. `used` turns true on the first attempt to
// redeem it, and `grant` then names the token family it produced, so a second attempt can
// revoke that family.
CREATE (k:Code {hash: $hash,
                client: $client,
                redirect_uri: $redirect_uri,
                challenge: $challenge,
                resource: $resource,
                scope: $scope,
                account: $account,
                tz: $tz,
                expires_s: $expires_s,
                used: false})
RETURN k.hash AS hash
