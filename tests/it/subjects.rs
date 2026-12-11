//! #59: subjects — one store, several subjects. Subject identity and slug dedup, the
//! omitted-subject resolution, cross-subject refusals (prerequisites and merges) with
//! cross-subject related links allowed, per-subject mastery spread, the pre-subject
//! migration (named from the first material, idempotent, skipped read-only), and the
//! subject-filtered tools.

use std::sync::{Arc, Mutex};

use keystone::Error;
use keystone::grade::{self, Key, NewQuestion};
use keystone::graph::{self, NewConcept, NewMaterial};
use keystone::mastery::{self, Status};
use keystone::mcp::tools::{
    AddConceptsInput, AddMaterialInput, AddSubjectInput, ConceptInput, ListInput,
    ListSubjectsInput, NextToStudyInput, ProgressInput, RecallInput, Tools,
};
use keystone::mcp::{Ids, Syncer};
use keystone::queries::{self, params, s};
use keystone::schema::{self, StoreConfig};
use keystone::store::StoreManager;
use keystone::study;

use super::common::{Store, count, store};

const NOW: &str = "2026-12-01T09:00:00Z";

fn concept(id: &str, name: &str, prerequisites: &[&str]) -> NewConcept {
    NewConcept {
        id: id.into(),
        name: name.into(),
        description: format!("About {name}"),
        prerequisites: prerequisites.iter().map(|p| p.to_string()).collect(),
        materials: vec![],
    }
}

fn with_material(id: &str, name: &str, material: &str) -> NewConcept {
    NewConcept {
        materials: vec![material.into()],
        ..concept(id, name, &[])
    }
}

#[test]
fn subject_find_or_create_normalises_and_dedups_the_slug() {
    let mut st = store();
    let first = graph::add_subject(&mut st.conn, "  Kannada   basics ", NOW).unwrap();
    assert_eq!(first.id, "kannada-basics");
    assert_eq!(first.name, "Kannada basics");
    assert!(first.created);

    // Same normalised name in another case and spacing: the same subject, not created.
    let again = graph::add_subject(&mut st.conn, "kannada BASICS", NOW).unwrap();
    assert_eq!(again.id, "kannada-basics");
    assert!(!again.created);

    // A different name with the same slug gets the next suffix.
    let punct = graph::add_subject(&mut st.conn, "Kannada basics!", NOW).unwrap();
    assert_eq!(punct.id, "kannada-basics-2");
    assert!(punct.created);

    // Resolution: exact id wins, else the normalised name; unknown is refused by name.
    let by_id = graph::resolve_subject(&mut st.conn, "kannada-basics-2").unwrap();
    assert_eq!(by_id.name, "Kannada basics!");
    let by_name = graph::resolve_subject(&mut st.conn, "  KANNADA   basics").unwrap();
    assert_eq!(by_name.id, "kannada-basics");
    match graph::resolve_subject(&mut st.conn, "Tamil") {
        Err(Error::UnknownSubject(n)) => assert_eq!(n, "Tamil"),
        other => panic!("expected UnknownSubject, got {other:?}"),
    }
    assert_eq!(graph::list_subjects(&mut st.conn).unwrap().len(), 2);
}

#[test]
fn add_concepts_omitted_subject_resolution_zero_one_many() {
    let mut st = store();
    // Zero subjects: the default is named from the first material the concepts link to.
    let material = NewMaterial {
        id: "mat-1".into(),
        title: "Malayalam chapter 1".into(),
        source: String::new(),
    };
    let added = graph::add_concepts(
        &mut st.conn,
        std::slice::from_ref(&material),
        &[with_material("letters", "Letters", "mat-1")],
        NOW,
    )
    .unwrap();
    let subject = added.subject.expect("a subject");
    assert_eq!(subject.name, "Malayalam chapter 1");
    assert_eq!(subject.id, "malayalam-chapter-1");
    assert!(subject.created);
    assert_eq!(
        graph::concept_subject(&mut st.conn, "letters")
            .unwrap()
            .unwrap()
            .id,
        subject.id
    );

    // Exactly one subject: omitted lands there.
    let added = graph::add_concepts(
        &mut st.conn,
        &[],
        &[concept("vowels", "Vowels", &["letters"])],
        NOW,
    )
    .unwrap();
    assert_eq!(added.subject.as_ref().unwrap().id, subject.id);
    assert!(!added.subject.unwrap().created);

    // Several subjects: omitted is refused, naming them, and writes nothing.
    graph::add_subject(&mut st.conn, "Hindi", NOW).unwrap();
    match graph::add_concepts(
        &mut st.conn,
        &[],
        &[concept("surprise", "Surprise", &[])],
        NOW,
    ) {
        Err(Error::SubjectRequired(names)) => {
            assert!(names.contains("Malayalam chapter 1"), "{names}");
            assert!(names.contains("Hindi"), "{names}");
        }
        other => panic!("expected SubjectRequired, got {other:?}"),
    }
    assert!(matches!(
        graph::concept_subject(&mut st.conn, "surprise"),
        Err(Error::UnknownConcept(_))
    ));

    // Naming one (in any case) puts the concept there.
    let added = graph::add_concepts_in_subject(
        &mut st.conn,
        &[],
        &[concept("surprise", "Surprise", &[])],
        NOW,
        Some("hindi"),
    )
    .unwrap();
    assert_eq!(added.subject.unwrap().id, "hindi");
    assert_eq!(
        graph::concept_subject(&mut st.conn, "surprise")
            .unwrap()
            .unwrap()
            .name,
        "Hindi"
    );
}

#[test]
fn cross_subject_prerequisites_and_merges_are_refused_links_are_allowed() {
    let mut st = store();
    graph::add_concepts_in_subject(
        &mut st.conn,
        &[],
        &[concept("a1", "Alpha one", &[])],
        NOW,
        Some("Alpha"),
    )
    .unwrap();
    graph::add_concepts_in_subject(
        &mut st.conn,
        &[],
        &[concept("b1", "Beta one", &[])],
        NOW,
        Some("Beta"),
    )
    .unwrap();

    // A prerequisite in another subject: refused, and nothing is added.
    match graph::add_concepts_in_subject(
        &mut st.conn,
        &[],
        &[concept("b2", "Beta two", &["a1"])],
        NOW,
        Some("Beta"),
    ) {
        Err(Error::CrossSubject(_)) => {}
        other => panic!("expected CrossSubject, got {other:?}"),
    }
    assert!(matches!(
        graph::concept_subject(&mut st.conn, "b2"),
        Err(Error::UnknownConcept(_))
    ));
    // The same guard on the bare edge write.
    assert!(matches!(
        graph::add_requires(&mut st.conn, "b1", "a1"),
        Err(Error::CrossSubject(_))
    ));

    // Merging across subjects is refused; a related link across subjects is allowed.
    assert!(matches!(
        graph::merge_concepts(&mut st.conn, "b1", "a1"),
        Err(Error::CrossSubject(_))
    ));
    assert!(graph::link_concepts(&mut st.conn, "b1", "a1").unwrap());

    // Within one subject, merging still works.
    graph::add_concepts_in_subject(
        &mut st.conn,
        &[],
        &[concept("a2", "Alpha two", &[])],
        NOW,
        Some("Alpha"),
    )
    .unwrap();
    graph::merge_concepts(&mut st.conn, "a2", "a1").unwrap();
    assert_eq!(count(&mut st.conn, "MATCH (c:Concept) RETURN count(c)"), 2);

    // The study queue filtered by subject only ever lists that subject.
    let alpha = study::next_to_study_subject(&mut st.conn, NOW, 10, Some("alpha")).unwrap();
    assert_eq!(
        alpha.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["a1"]
    );
    assert_eq!(alpha[0].subject_name.as_deref(), Some("Alpha"));
    let all = study::next_to_study(&mut st.conn, NOW, 10).unwrap();
    assert_eq!(all.len(), 2);
}

#[test]
fn a_concept_keeps_its_subject_when_readded_elsewhere() {
    let mut st = store();
    graph::add_concepts_in_subject(
        &mut st.conn,
        &[],
        &[concept("a1", "Alpha one", &[])],
        NOW,
        Some("Alpha"),
    )
    .unwrap();
    match graph::add_concepts_in_subject(
        &mut st.conn,
        &[],
        &[concept("a1", "Alpha one", &[])],
        NOW,
        Some("Beta"),
    ) {
        Err(Error::CrossSubject(_)) => {}
        other => panic!("expected CrossSubject, got {other:?}"),
    }
    assert_eq!(
        graph::concept_subject(&mut st.conn, "a1")
            .unwrap()
            .unwrap()
            .name,
        "Alpha"
    );
}

fn short_question(conn: &mut keystone::relate::Connection, qid: &str, concept_id: &str) {
    grade::create_question(
        conn,
        &NewQuestion {
            id: qid.into(),
            concept_id: concept_id.into(),
            prompt: format!("{qid}?"),
            choices: vec![],
            key: Key::ShortExact {
                accepted: vec!["x".into()],
                case_sensitive: false,
            },
        },
        NOW,
    )
    .unwrap();
}

/// #59's load-bearing case: subject B started two months after subject A, so B's concept
/// masters on its own 3-day spread (required span measured from B's first answer), not the
/// store-wide 14-day cap A's age would impose.
#[test]
fn spread_is_measured_from_each_subjects_first_answer() {
    let mut st = store();
    graph::add_concepts_in_subject(
        &mut st.conn,
        &[],
        &[concept("a1", "Alpha one", &[])],
        NOW,
        Some("Alpha"),
    )
    .unwrap();
    graph::add_concepts_in_subject(
        &mut st.conn,
        &[],
        &[concept("b1", "Beta one", &[])],
        NOW,
        Some("Beta"),
    )
    .unwrap();
    short_question(&mut st.conn, "a-q1", "a1");
    for q in ["b-q1", "b-q2", "b-q3"] {
        short_question(&mut st.conn, q, "b1");
    }
    let answer = |st: &mut Store, q: &str, aid: &str, at: &str, cid: &str| {
        mastery::submit_and_evaluate(&mut st.conn, q, aid, "x", at, cid).unwrap()
    };
    // Subject A is answered on day 0, subject B on days 60-62.
    answer(&mut st, "a-q1", "a-1", "2026-01-01T09:00:00Z", "m-a1");
    answer(&mut st, "b-q1", "b-1", "2026-03-02T09:00:00Z", "m-b1");
    answer(&mut st, "b-q2", "b-2", "2026-03-03T09:00:00Z", "m-b2");
    let third = answer(&mut st, "b-q3", "b-3", "2026-03-04T09:00:00Z", "m-b3");
    let evaluation = third.evaluation.expect("keystone-graded");
    assert_eq!(evaluation.report.status, Status::Mastered);
    assert!(evaluation.report.spread_met, "{:?}", evaluation.report);
    // B's subject span at the third answer is 2 days; 30% of it (51840s) is the requirement,
    // far below the 14-day cap a store-wide start (day 0) would set at day 62.
    assert_eq!(evaluation.report.subject_span_secs, 2 * 86_400);
    assert_eq!(evaluation.report.required_span_secs, 51_840);
    assert_eq!(
        mastery::evaluate_concept(&mut st.conn, "b1", "2026-03-04T09:00:00Z")
            .unwrap()
            .status,
        Status::Mastered
    );
}

/// Seeds a pre-subject store the old way: raw concept/material writes, no Subject nodes.
fn seed_old_store(path: &std::path::Path) {
    let (db, _) = schema::open(path, &StoreConfig::default()).unwrap();
    let mut conn = db.connect().unwrap();
    for (id, title, at) in [
        ("m-late", "Later material", "2026-01-02T09:00:00Z"),
        ("m-early", "Kannada basics", "2026-01-01T09:00:00Z"),
    ] {
        queries::CREATE_MATERIAL
            .run_applied(
                &mut conn,
                params([
                    ("id", s(id)),
                    ("title", s(title)),
                    ("source", s("")),
                    ("now", s(at)),
                ]),
            )
            .unwrap();
    }
    for (id, at) in [
        ("c-late", "2026-01-02T09:00:00Z"),
        ("c-early", "2026-01-01T09:00:00Z"),
    ] {
        queries::CREATE_CONCEPT
            .run_applied(
                &mut conn,
                params([
                    ("id", s(id)),
                    ("name", s(id)),
                    ("description", s("")),
                    ("now", s(at)),
                ]),
            )
            .unwrap();
    }
    for (cid, mid) in [("c-late", "m-late"), ("c-early", "m-early")] {
        queries::LINK_CONCEPT_MATERIAL
            .run_applied(
                &mut conn,
                params([("concept_id", s(cid)), ("material_id", s(mid))]),
            )
            .unwrap();
    }
    conn.query(
        "MATCH (c:Concept {id: 'c-late'}) SET c.retired_at = datetime('2026-01-03T09:00:00Z')",
    )
    .unwrap();
}

#[test]
fn pre_subject_store_migrates_named_from_the_first_material_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ann.rl");
    seed_old_store(&path);

    // Read-only open writes nothing: no subjects appear in a copy opened read-only.
    let copy_path = dir.path().join("old.rl");
    std::fs::copy(&path, &copy_path).unwrap();
    let (ro_db, _) = schema::open_read_only(&copy_path).unwrap();
    let mut ro = ro_db.connect().unwrap();
    assert!(graph::list_subjects(&mut ro).unwrap().is_empty());
    assert_eq!(graph::concept_subject(&mut ro, "c-early").unwrap(), None);

    // The first writable open migrates: one subject named from the earliest concept's
    // material, live and retired concepts alike linked, counts covering live only.
    let manager = StoreManager::new(dir.path(), 4, StoreConfig::default()).unwrap();
    let subjects = manager
        .with_connection("ann", graph::list_subjects)
        .unwrap();
    assert_eq!(subjects.len(), 1);
    assert_eq!(subjects[0].name, "Kannada basics");
    assert_eq!(subjects[0].id, "kannada-basics");
    assert_eq!(
        subjects[0].concepts, 1,
        "the retired concept counts nowhere"
    );
    manager
        .with_connection("ann", |conn| {
            assert_eq!(
                graph::concept_subject(conn, "c-late")?.unwrap().name,
                "Kannada basics",
                "a retired concept keeps its subject edge"
            );
            Ok(())
        })
        .unwrap();

    // Idempotent: reopening creates no second subject.
    drop(manager);
    let manager = StoreManager::new(dir.path(), 4, StoreConfig::default()).unwrap();
    let subjects = manager
        .with_connection("ann", graph::list_subjects)
        .unwrap();
    assert_eq!(subjects.len(), 1);
}

// Tools ------------------------------------------------------------------------------------------------

struct TestClock(Arc<Mutex<String>>);

impl TestClock {
    fn new(at: &str) -> Self {
        Self(Arc::new(Mutex::new(at.to_string())))
    }
    fn set(&self, at: &str) {
        *self.0.lock().unwrap() = at.to_string();
    }
    fn clock(&self) -> keystone::mcp::Clock {
        let c = self.0.clone();
        Arc::new(move || c.lock().unwrap().clone())
    }
}

fn tool_concept(id: &str, prerequisites: &[&str]) -> ConceptInput {
    ConceptInput {
        id: id.into(),
        name: format!("Topic {id}"),
        description: String::new(),
        prerequisites: prerequisites.iter().map(|p| p.to_string()).collect(),
        materials: vec![],
    }
}

fn disabled_tools(dir: &std::path::Path) -> (Arc<Tools>, Arc<StoreManager>) {
    let manager = Arc::new(StoreManager::new(dir, 4, StoreConfig::default()).unwrap());
    let tools = Arc::new(Tools::new(
        manager.clone(),
        keystone::dashboard::ChangeFeed::new(),
        TestClock::new(NOW).clock(),
        Ids::new("t"),
        None,
        Syncer::disabled(),
    ));
    (tools, manager)
}

/// Review Finding 1: the tool path passes no materials of its own, so the omitted-subject
/// default must be named from the **stored** material added earlier, not "First subject".
#[tokio::test]
async fn omitted_subject_default_is_named_from_the_stored_material() {
    let dir = tempfile::tempdir().unwrap();
    let (tools, _manager) = disabled_tools(dir.path());
    tools
        .add_material(
            "ann",
            AddMaterialInput {
                id: "ch1".into(),
                title: "Kannada basics".into(),
                source: String::new(),
            },
        )
        .await
        .unwrap();
    let added = tools
        .add_concepts(
            "ann",
            AddConceptsInput {
                concepts: vec![ConceptInput {
                    materials: vec!["ch1".into()],
                    ..tool_concept("letters", &[])
                }],
                subject: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(added["subject"]["name"], "Kannada basics", "{added}");
    assert_eq!(added["subject"]["id"], "kannada-basics");
    assert_eq!(added["subject"]["created"], true);
    let listed = tools
        .list_subjects("ann", ListSubjectsInput {})
        .await
        .unwrap();
    assert_eq!(listed["subjects"].as_array().unwrap().len(), 1);
    assert_eq!(listed["subjects"][0]["name"], "Kannada basics");
    assert_eq!(listed["subjects"][0]["concepts"], 1);
}

/// Review Finding 6: `progress`'s getting_started scope is exactly `next_to_study`'s and
/// `due_for_review`'s — no live topics in the requested scope (whole record, or the
/// filtered subject), an existing-but-empty subject included.
#[tokio::test]
async fn progress_getting_started_follows_the_requested_scope() {
    let dir = tempfile::tempdir().unwrap();
    let (tools, manager) = disabled_tools(dir.path());
    let has_gs = |v: &serde_json::Value| v.get("getting_started").is_some();

    // Empty record: present.
    let v = tools
        .progress("ann", ProgressInput::default())
        .await
        .unwrap();
    assert!(has_gs(&v), "{v}");

    // Retired-only record: still present (no live topics store-wide).
    manager
        .with_connection("ann", |conn| {
            graph::add_concepts(conn, &[], &[concept("gone", "Gone", &[])], NOW)?;
            graph::retire_concept(conn, "gone", NOW)?;
            Ok(())
        })
        .unwrap();
    let v = tools
        .progress("ann", ProgressInput::default())
        .await
        .unwrap();
    assert!(has_gs(&v), "retired-only: {v}");

    // A live topic in Alpha: absent store-wide and for Alpha.
    tools
        .add_concepts(
            "ann",
            AddConceptsInput {
                concepts: vec![tool_concept("live", &[])],
                subject: Some("Alpha".into()),
            },
        )
        .await
        .unwrap();
    let v = tools
        .progress("ann", ProgressInput::default())
        .await
        .unwrap();
    assert!(!has_gs(&v), "live store-wide: {v}");
    let v = tools
        .progress(
            "ann",
            ProgressInput {
                subject: Some("Alpha".into()),
            },
        )
        .await
        .unwrap();
    assert!(!has_gs(&v), "live in Alpha: {v}");

    // An existing-but-empty subject: present, with the subject echo and zero counts.
    tools
        .add_subject(
            "ann",
            AddSubjectInput {
                name: "Empty".into(),
            },
        )
        .await
        .unwrap();
    let v = tools
        .progress(
            "ann",
            ProgressInput {
                subject: Some("Empty".into()),
            },
        )
        .await
        .unwrap();
    assert!(has_gs(&v), "empty subject: {v}");
    assert_eq!(v["subject"]["id"], "empty");
    assert_eq!(v["subject"]["name"], "Empty");
    assert_eq!(v["concepts"]["total"], 0);
}

#[tokio::test]
async fn subject_filtered_tools_scope_every_queue() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(StoreManager::new(dir.path(), 4, StoreConfig::default()).unwrap());
    let clock = TestClock::new(NOW);
    let tools = Arc::new(Tools::new(
        manager.clone(),
        keystone::dashboard::ChangeFeed::new(),
        clock.clock(),
        Ids::new("t"),
        None,
        Syncer::disabled(),
    ));

    // add_subject: find-or-create by normalised name.
    let created = tools
        .add_subject(
            "ann",
            AddSubjectInput {
                name: " Alpha ".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(created["id"], "alpha");
    assert_eq!(created["created"], true);
    let again = tools
        .add_subject(
            "ann",
            AddSubjectInput {
                name: "ALPHA".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(again["created"], false);

    // Two subjects, one ready topic each, mastered over three days each so both are due
    // for review by 2026-12-10.
    for (subject, concept_id, qids) in [
        ("Alpha", "alpha-topic", ["aq1", "aq2", "aq3"]),
        ("Beta", "beta-topic", ["bq1", "bq2", "bq3"]),
    ] {
        tools
            .add_concepts(
                "ann",
                AddConceptsInput {
                    concepts: vec![tool_concept(concept_id, &[])],
                    subject: Some(subject.into()),
                },
            )
            .await
            .unwrap();
        manager
            .with_connection("ann", |conn| {
                for qid in qids {
                    short_question(conn, qid, concept_id);
                }
                Ok(())
            })
            .unwrap();
    }
    for (qid, at) in [
        ("aq1", "2026-12-01T09:00:00Z"),
        ("aq2", "2026-12-02T09:00:00Z"),
        ("aq3", "2026-12-03T09:00:00Z"),
        ("bq1", "2026-12-01T09:00:00Z"),
        ("bq2", "2026-12-02T09:00:00Z"),
        ("bq3", "2026-12-03T09:00:00Z"),
    ] {
        manager
            .with_connection("ann", |conn| {
                mastery::submit_and_evaluate(
                    conn,
                    qid,
                    &format!("ans-{qid}"),
                    "x",
                    at,
                    &format!("mc-{qid}"),
                )?;
                Ok(())
            })
            .unwrap();
    }

    // list_subjects: both subjects, one mastered topic each.
    let listed = tools
        .list_subjects("ann", ListSubjectsInput {})
        .await
        .unwrap();
    let names: Vec<&str> = listed["subjects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Alpha", "Beta"], "{listed}");
    assert_eq!(listed["subjects"][0]["mastered"], 1);

    // Omitted subject with several subjects: refused, naming them.
    let err = tools
        .add_concepts(
            "ann",
            AddConceptsInput {
                concepts: vec![tool_concept("orphan", &[])],
                subject: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert!(
        err.message.contains("Alpha") && err.message.contains("Beta"),
        "{}",
        err.message
    );

    clock.set("2026-12-10T09:00:00Z");

    // next_to_study: unfiltered sees both (as due checks), filtered only its subject's.
    let all = tools
        .next_to_study("ann", NextToStudyInput::default())
        .await
        .unwrap();
    assert_eq!(all["items"].as_array().unwrap().len(), 2, "{all}");
    let alpha_only = tools
        .next_to_study(
            "ann",
            NextToStudyInput {
                limit: None,
                subject: Some("alpha".into()),
            },
        )
        .await
        .unwrap();
    let ids: Vec<&str> = alpha_only["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["concept_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["alpha-topic"], "{alpha_only}");
    assert_eq!(alpha_only["subject"]["name"], "Alpha");

    // due_for_review: filtered lists one subject's due topic, unfiltered both.
    let due_alpha = tools
        .due_for_review(
            "ann",
            ListInput {
                limit: None,
                subject: Some("Alpha".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(due_alpha["total"], 1, "{due_alpha}");
    assert_eq!(due_alpha["due"][0]["subject_name"], "Alpha");

    // at_risk: filtered runs and echoes the subject (nothing is at risk here).
    let risk = tools
        .at_risk(
            "ann",
            ListInput {
                limit: None,
                subject: Some("Beta".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(risk["total"], 0);
    assert_eq!(risk["subject"]["id"], "beta");

    // progress: filtered counts only that subject.
    let progress_alpha = tools
        .progress(
            "ann",
            ProgressInput {
                subject: Some("Alpha".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(progress_alpha["concepts"]["total"], 1, "{progress_alpha}");
    assert_eq!(progress_alpha["questions"], 3);
    assert_eq!(progress_alpha["answers"]["total"], 3);
    let progress_all = tools
        .progress("ann", ProgressInput::default())
        .await
        .unwrap();
    assert_eq!(progress_all["concepts"]["total"], 2);
    assert_eq!(progress_all["answers"]["total"], 6);

    // recall: filtered to Alpha never returns the Beta topic, and vice versa.
    let found_alpha = tools
        .recall(
            "ann",
            RecallInput {
                text: "beta".into(),
                limit: None,
                depth: None,
                subject: Some("Alpha".into()),
            },
        )
        .await
        .unwrap();
    assert!(
        found_alpha["results"].as_array().unwrap().is_empty(),
        "{found_alpha}"
    );
    let found_beta = tools
        .recall(
            "ann",
            RecallInput {
                text: "beta".into(),
                limit: None,
                depth: None,
                subject: None,
            },
        )
        .await
        .unwrap();
    assert!(
        found_beta["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["concept_id"] == "beta-topic"),
        "{found_beta}"
    );

    // An unknown subject is refused with its own code, on reads alike.
    let err = tools
        .next_to_study(
            "ann",
            NextToStudyInput {
                limit: None,
                subject: Some("Nope".into()),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "unknown_subject");
    // An empty subject is invalid input, not an unknown subject.
    let err = tools
        .progress(
            "ann",
            ProgressInput {
                subject: Some("  ".into()),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "invalid_input");
}
