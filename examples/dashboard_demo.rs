//! A throwaway dashboard server for trying the page and for the Playwright check.
//!
//! ```sh
//! timeout 120 cargo run --example dashboard_demo -- 127.0.0.1:7878
//! ```
//!
//! Seeds a student `ann` with two concepts and one question in a temporary directory, serves the
//! dashboard, and records one more answer (then publishes on the change feed, as a real writer
//! would after its commit) for each line read on stdin. It is not part of the product.

use std::io::BufRead;
use std::sync::Arc;

use keystone::dashboard::{self, ChangeFeed, ChangeKind};
use keystone::graph::{self, NewConcept};
use keystone::queries::{self, params, s};
use keystone::relate::Value;
use keystone::schema::StoreConfig;
use keystone::store::StoreManager;

const NOW: &str = "2026-12-01T09:00:00Z";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7878".into());
    let dir = tempfile::tempdir()?;
    let manager = Arc::new(StoreManager::new(dir.path(), 4, StoreConfig::default())?);
    manager.with_connection("ann", |conn| {
        let concept = |id: &str, name: &str, pre: &[&str]| NewConcept {
            id: id.into(),
            name: name.into(),
            description: format!("About {name}."),
            prerequisites: pre.iter().map(|p| p.to_string()).collect(),
            materials: vec![],
        };
        graph::add_concepts(
            conn,
            &[],
            &[
                concept("fractions", "Fractions", &[]),
                concept("ratios", "Ratios", &["fractions"]),
            ],
            NOW,
        )?;
        queries::CREATE_QUESTION.run_applied(
            conn,
            params([
                ("id", s("q1")),
                ("concept_id", s("fractions")),
                ("kind", s("short_exact")),
                ("prompt", s("What is 1/2 as a decimal?")),
                ("key", s("0.5")),
                ("choices", Value::Null),
                ("now", s(NOW)),
            ]),
        )?;
        Ok(())
    })?;

    let feed = ChangeFeed::new();
    let writer = {
        let (manager, feed) = (manager.clone(), feed.clone());
        std::thread::spawn(move || {
            let mut n = 0;
            for line in std::io::stdin().lock().lines() {
                if line.is_err() {
                    break;
                }
                n += 1;
                let res = manager.with_connection("ann", |conn| {
                    queries::RECORD_ANSWER.run_applied(
                        conn,
                        params([
                            ("id", s(&format!("a{n}"))),
                            ("question_id", s("q1")),
                            ("verbatim", s(&format!("answer number {n}"))),
                            ("correct", Value::Bool(n % 2 == 0)),
                            ("grader", s("keystone")),
                            ("answered_at", s(&format!("2026-12-01T10:{n:02}:00Z"))),
                            ("day", s("2026-12-01")),
                        ]),
                    )?;
                    Ok(())
                });
                match res {
                    Ok(()) => feed.publish("ann", ChangeKind::Answer),
                    Err(e) => eprintln!("answer failed: {e}"),
                }
            }
        })
    };

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    eprintln!("dashboard on http://{}", listener.local_addr()?);
    dashboard::serve(listener, manager.clone(), feed, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    drop(writer);
    manager.shutdown()?;
    Ok(())
}
