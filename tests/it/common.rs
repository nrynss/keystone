//! Helpers shared by several test modules. Each was once copied, identically, into every file
//! that used it.

use std::path::Path;
use std::time::Duration;

use keystone::relate::{Connection, Database, QueryResult, Value};
use keystone::schema::{self, StoreConfig};
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{Peer, RoleClient, RunningService};
use serde_json::Value as Json;

/// A fresh store in its own temporary directory.
pub struct Store {
    pub dir: tempfile::TempDir,
    pub _db: Database,
    pub conn: Connection,
}

pub fn store() -> Store {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = schema::open(dir.path().join("t.rl"), &StoreConfig::default()).unwrap();
    let conn = db.connect().unwrap();
    Store { dir, _db: db, conn }
}

/// The single integer a counting query returns.
pub fn count(conn: &mut Connection, q: &str) -> i64 {
    match conn.query(q).unwrap().rows[0][0] {
        Value::Int(n) => n,
        ref v => panic!("{v:?}"),
    }
}

/// The value in column `name` of row `row`.
pub fn col<'a>(r: &'a QueryResult, row: usize, name: &str) -> &'a Value {
    let i = r.header.columns.iter().position(|c| c == name).unwrap();
    &r.rows[row][i]
}

/// The `.rl` files in `dir`, sorted.
pub fn rl_files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".rl"))
        .collect();
    v.sort();
    v
}

// MCP over HTTP (`mcp_http`, `mcp_public`) -------------------------------------------------------

pub type Client = RunningService<RoleClient, ()>;

pub async fn call_raw(peer: &Peer<RoleClient>, name: &str, args: Json) -> CallToolResult {
    let args = args.as_object().unwrap().clone();
    tokio::time::timeout(
        Duration::from_secs(60),
        peer.call_tool(CallToolRequestParams::new(name.to_string()).with_arguments(args)),
    )
    .await
    .expect("tool call timed out")
    .unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Calls a tool that must succeed; returns its structured content.
pub async fn ok(peer: &Peer<RoleClient>, name: &str, args: Json) -> Json {
    let r = call_raw(peer, name, args).await;
    let v = r.structured_content.clone().expect("structured content");
    assert_eq!(r.is_error, Some(false), "{name}: {v}");
    // The text content is the same JSON, plus a final `Dashboard: …` line when the structured
    // content carries a dashboard_url.
    let text = r.content[0].as_text().unwrap();
    match v.get("dashboard_url").and_then(Json::as_str) {
        Some(url) => assert_eq!(text.text, format!("{}\nDashboard: {url}", v), "{name}"),
        None => assert_eq!(text.text, v.to_string(), "{name}: no dashboard_url"),
    }
    v
}
