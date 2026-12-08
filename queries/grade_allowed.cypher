MATCH (m:Meta {key: 'keystone'})
RETURN coalesce(m.keys_removed, false) AS keys_removed
