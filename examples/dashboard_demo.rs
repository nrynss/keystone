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
use keystone::grade::{self, Key, NewQuestion};
use keystone::graph::{self, NewConcept};
use keystone::schema::StoreConfig;
use keystone::store::StoreManager;

const NOW: &str = "2026-12-01T09:00:00Z";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7878".into());
    let dir = tempfile::tempdir()?;
    // A stable, read-only copy of the guide lets query replay tests compare the same rows.
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/samples/algebra.rl"),
        dir.path().join("query-demo.rl"),
    )?;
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
        grade::create_question(
            conn,
            &NewQuestion {
                id: "q1".into(),
                concept_id: "fractions".into(),
                prompt: "What is 1/2 as a decimal?".into(),
                choices: vec![],
                key: Key::ShortExact {
                    accepted: vec!["0.5".into()],
                    case_sensitive: false,
                },
            },
            NOW,
        )?;
        Ok(())
    })?;

    // Independent graph fixture; the slip uses the normal mastery write path below.
    manager.with_connection("graph-demo", |conn| {
        let concept = |id: &str, name: &str, pre: Vec<String>| NewConcept {
            id: id.into(),
            name: name.into(),
            description: format!("About {name}."),
            prerequisites: pre,
            materials: vec![],
        };
        graph::add_concepts(
            conn,
            &[],
            &[
                concept("fractions", "Fractions", vec![]),
                concept("ratios", "Ratios", vec!["fractions".into()]),
                concept("decimals", "Decimals", vec!["fractions".into()]),
                concept("rates", "Rates", vec!["ratios".into()]),
            ],
            NOW,
        )?;
        grade::create_question(
            conn,
            &NewQuestion {
                id: "graph-q".into(),
                concept_id: "fractions".into(),
                prompt: "What is 1/2 as a decimal?".into(),
                choices: vec![],
                key: Key::ShortExact {
                    accepted: vec!["0.5".into()],
                    case_sensitive: false,
                },
            },
            NOW,
        )?;
        conn.query("MATCH (c:Concept) SET c.status = 'mastered'")?;
        Ok(())
    })?;

    let feed = ChangeFeed::new();
    let writer = {
        let (manager, feed) = (manager.clone(), feed.clone());
        std::thread::spawn(move || {
            let mut n = 0;
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if line == "slip" {
                    let result = manager.with_connection("graph-demo", |conn| {
                        keystone::mastery::submit_and_evaluate(
                            conn,
                            "graph-q",
                            "slip-answer",
                            "0.4",
                            "2026-12-09T10:00:00Z",
                            "slip-change",
                        )?;
                        Ok(())
                    });
                    match result {
                        Ok(()) => feed.publish("graph-demo", ChangeKind::Answer),
                        Err(e) => eprintln!("slip failed: {e}"),
                    }
                    continue;
                }
                n += 1;
                // Odd answers are wrong, even ones right ("0.5").
                let said = if n % 2 == 0 { "0.5" } else { "0.4" };
                let res = manager.with_connection("ann", |conn| {
                    grade::submit_answer(
                        conn,
                        "q1",
                        &format!("a{n}"),
                        said,
                        &format!("2026-12-01T10:{n:02}:00Z"),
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
