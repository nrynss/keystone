// One pending email sign-in code per address, keyed by the account it signs in to
// (`em-<hash of the normalised address>`): a new code replaces the old one.
CREATE CONSTRAINT auth_email_code_account_unique IF NOT EXISTS FOR (e:EmailCode) REQUIRE e.account IS UNIQUE
