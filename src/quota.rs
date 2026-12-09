//! Efficient quota checks on live nodes, under the student's writer lock.
use crate::mcp::error::ToolError;
use crate::queries::{params, s};
use relate::{Connection, Value};

pub fn count(conn: &mut Connection, label: &str) -> Result<usize, ToolError> {
    let query = match label {
        "concept" => "MATCH (n:Concept) RETURN count(n) AS n",
        "question" => "MATCH (n:Question) RETURN count(n) AS n",
        "answer" => "MATCH (n:Answer) RETURN count(n) AS n",
        _ => return Err(ToolError::internal()),
    };
    let result = conn.query(query).map_err(crate::Error::from)?;
    match result.rows.first().and_then(|r| r.first()) {
        Some(Value::Int(n)) if *n >= 0 => Ok(*n as usize),
        _ => Err(ToolError::internal()),
    }
}

pub fn concept_exists(conn: &mut Connection, id: &str) -> Result<bool, ToolError> {
    let result = conn
        .query_with_params(
            "MATCH (n:Concept {id: $id}) RETURN n.id",
            params([("id", s(id))]),
        )
        .map_err(crate::Error::from)?;
    Ok(!result.rows.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counts_all_live_nodes_and_checks_membership() {
        let (db, _) = crate::schema::open(":memory:", &Default::default()).unwrap();
        let mut conn = db.connect().unwrap();
        assert_eq!(count(&mut conn, "concept").unwrap(), 0);
        conn.query("CREATE (:Concept {id: 'first'})").unwrap();
        assert_eq!(count(&mut conn, "concept").unwrap(), 1);
        assert!(concept_exists(&mut conn, "first").unwrap());
        assert!(!concept_exists(&mut conn, "second").unwrap());
        conn.query("MATCH (n:Concept) DELETE n").unwrap();
        assert_eq!(count(&mut conn, "concept").unwrap(), 0);
    }
}
