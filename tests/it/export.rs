use keystone::{Error, export};
use relate::{Database, Value};

fn count(conn: &mut relate::Connection, query: &str) -> i64 {
    let r = conn.query(query).unwrap();
    match &r.rows[0][0] {
        Value::Int(n) => *n,
        other => panic!("unexpected count {other:?}"),
    }
}

#[test]
fn export_removes_keys_preserves_graph_and_never_changes_source() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.rl");
    let out = dir.path().join("classmate.rl");
    Database::clone(
        "samples/algebra.rl",
        source.to_str().unwrap(),
        Default::default(),
    )
    .unwrap();
    let writable = Database::open(source.to_str().unwrap()).unwrap();
    let mut writable_conn = writable.connect().unwrap();
    let concept = writable_conn
        .query("MATCH (c:Concept) RETURN c.id LIMIT 1")
        .unwrap();
    let concept_id = match &concept.rows[0][0] {
        Value::String(s) => s.to_string(),
        v => panic!("unexpected concept id {v:?}"),
    };
    let marker = "leak-marker-T6-5-927";
    keystone::grade::create_question(
        &mut writable_conn,
        &keystone::grade::NewQuestion {
            id: "export-probe".into(),
            concept_id,
            prompt: "probe".into(),
            choices: vec![],
            key: keystone::grade::Key::ShortExact {
                accepted: vec![marker.into()],
                case_sensitive: true,
            },
        },
        "2026-12-08T00:00:00Z",
    )
    .unwrap();
    drop(writable_conn);
    writable.checkpoint_if_pending().unwrap();
    drop(writable);
    let before = std::fs::read(&source).unwrap();

    let source_db = Database::open_read_only(source.to_str().unwrap()).unwrap();
    let mut source_conn = source_db.connect().unwrap();
    let keys = source_conn.query("MATCH (k:AnswerKey) RETURN k").unwrap();
    assert!(
        !keys.rows.is_empty(),
        "fixture must exercise answer key removal"
    );
    let nodes = count(&mut source_conn, "MATCH (n) RETURN count(n)");
    let key_nodes = count(&mut source_conn, "MATCH (n:AnswerKey) RETURN count(n)");
    let rels = count(&mut source_conn, "MATCH ()-[r]->() RETURN count(r)");
    let key_rels = count(&mut source_conn, "MATCH ()-[r:HAS_KEY]->() RETURN count(r)");
    drop(source_conn);
    drop(source_db);

    export::without_keys(&source, &out).unwrap();
    assert_eq!(std::fs::read(&source).unwrap(), before);
    let db = Database::open_read_only(out.to_str().unwrap()).unwrap();
    let mut conn = db.connect().unwrap();
    assert_eq!(count(&mut conn, "MATCH (n:AnswerKey) RETURN count(n)"), 0);
    assert_eq!(
        count(&mut conn, "MATCH ()-[r:HAS_KEY]->() RETURN count(r)"),
        0
    );
    assert_eq!(
        count(&mut conn, "MATCH (n) RETURN count(n)"),
        nodes - key_nodes
    );
    assert_eq!(
        count(&mut conn, "MATCH ()-[r]->() RETURN count(r)"),
        rels - key_rels
    );
    assert_eq!(
        count(
            &mut conn,
            "MATCH (m:Meta {key:'keystone'}) WHERE m.keys_removed = true RETURN count(m)"
        ),
        1
    );
    let visible = conn.query("MATCH (n) RETURN n").unwrap();
    let exported = format!("{:?}", visible.rows);
    assert!(!exported.contains(marker), "answer key marker leaked");
    let edge_rows = conn.query("MATCH ()-[r]->() RETURN r").unwrap();
    assert!(
        !format!("{:?}", edge_rows.rows).contains(marker),
        "answer key marker leaked in relationship rows"
    );
    drop(conn);
    drop(db);
    let bundle_bytes = std::fs::read(&out).unwrap();
    assert!(
        !bundle_bytes
            .windows(marker.len())
            .any(|w| w == marker.as_bytes()),
        "answer key marker leaked in bundle bytes"
    );

    let db = Database::open(out.to_str().unwrap()).unwrap();
    let mut conn = db.connect().unwrap();
    assert!(matches!(
        keystone::grade::submit_answer(
            &mut conn,
            "export-probe",
            "attempt",
            marker,
            "2026-12-08T00:00:00Z"
        ),
        Err(Error::KeysRemoved)
    ));
    assert!(matches!(
        keystone::grade::grade_free_text(&mut conn, "attempt", true, "2026-12-08T00:00:00Z"),
        Err(Error::KeysRemoved)
    ));
    drop(conn);
    drop(db);

    assert!(matches!(
        export::without_keys(&source, &out),
        Err(Error::OutputExists(_))
    ));
    assert!(matches!(
        export::without_keys(&source, &source),
        Err(Error::OutputExists(_))
    ));
    assert_eq!(std::fs::read(&source).unwrap(), before);
}

#[test]
fn export_leaves_retired_concepts_out() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.rl");
    let out = dir.path().join("shared.rl");
    let now = "2026-12-08T00:00:00Z";
    {
        let (db, _) =
            keystone::schema::open(&source, &keystone::schema::StoreConfig::default()).unwrap();
        let mut conn = db.connect().unwrap();
        let concept = |id: &str, prereqs: &[&str]| keystone::graph::NewConcept {
            id: id.into(),
            name: id.to_uppercase(),
            description: String::new(),
            prerequisites: prereqs.iter().map(|p| p.to_string()).collect(),
            materials: vec![],
        };
        keystone::graph::add_concepts(
            &mut conn,
            &[],
            &[
                concept("a", &[]),
                concept("b", &["a"]),
                concept("c", &["b"]),
            ],
            now,
        )
        .unwrap();
        for (qid, cid) in [("q-a", "a"), ("q-b", "b"), ("q-c", "c")] {
            keystone::grade::create_question(
                &mut conn,
                &keystone::grade::NewQuestion {
                    id: qid.into(),
                    concept_id: cid.into(),
                    prompt: format!("prompt {qid}"),
                    choices: vec![],
                    key: keystone::grade::Key::Numeric {
                        value: 1.0,
                        tolerance: 0.0,
                    },
                },
                now,
            )
            .unwrap();
        }
        // An answer on b before it is retired: retired history must not reach the export.
        keystone::mastery::submit_and_evaluate(&mut conn, "q-b", "ans-b", "1", now, "mc-b")
            .unwrap();
        keystone::graph::retire_concept(&mut conn, "b", now).unwrap();
        drop(conn);
        db.checkpoint_if_pending().unwrap();
    }
    let before = std::fs::read(&source).unwrap();
    export::without_keys(&source, &out).unwrap();
    assert_eq!(std::fs::read(&source).unwrap(), before, "source untouched");

    let db = Database::open_read_only(out.to_str().unwrap()).unwrap();
    let mut conn = db.connect().unwrap();
    assert_eq!(
        count(&mut conn, "MATCH (c:Concept) RETURN count(c)"),
        2,
        "a and c remain"
    );
    assert_eq!(
        count(&mut conn, "MATCH (c:Concept {id: 'b'}) RETURN count(c)"),
        0
    );
    assert_eq!(
        count(&mut conn, "MATCH (q:Question {id: 'q-b'}) RETURN count(q)"),
        0,
        "the retired topic's question is left out"
    );
    assert_eq!(count(&mut conn, "MATCH (a:Answer) RETURN count(a)"), 0);
    assert_eq!(
        count(&mut conn, "MATCH (m:MasteryChange) RETURN count(m)"),
        0
    );
    // a's stored dependents in the copy recounts what remains (nothing rests on it now).
    let r = conn
        .query("MATCH (c:Concept {id: 'a'}) RETURN c.dependents")
        .unwrap();
    assert_eq!(r.rows[0][0], Value::Int(0));
    assert_eq!(
        count(&mut conn, "MATCH ()-[r:REQUIRES]->() RETURN count(r)"),
        0,
        "edges through the retired topic are gone with it"
    );
}
