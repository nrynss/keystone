// An account's dashboard sessions, newest first (`seq` orders those created in the same second). Past `Limits::sessions_per_account` a new
// sign-in deletes the oldest (auth_session_delete).
MATCH (:Account {id: $account})-[:SIGNED_IN]->(s:Session)
RETURN s.hash AS hash, s.created_s AS created_s
ORDER BY s.created_s DESC, s.seq DESC
