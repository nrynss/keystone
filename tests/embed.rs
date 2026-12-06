//! T5.2 acceptance: concepts are embedded on add, the vectors persist across reopen, and a store
//! embedded with another model is refused with a clear error.
//!
//! Most tests use `HashEmbedder` (deterministic, no model). `real_model_*` runs fastembed's
//! `BAAI/bge-small-en-v1.5`; it is `#[ignore]`d because the first run downloads about 130 MB into
//! `target/fastembed-cache`. Run it with `cargo test --test embed -- --ignored`.

use std::path::Path;
use std::sync::Arc;

use keystone::embed::{self, Embedder, FastEmbedder, HashEmbedder};
use keystone::graph::{self, NewConcept, NewMaterial};
use keystone::queries::{self, params, s};
use keystone::relate::{Connection, Database, Value};
use keystone::schema::{self, EmbeddingContract, StoreConfig};
use keystone::{Error, Result};

const NOW: &str = "2026-12-06T09:00:00Z";

fn config(e: &dyn Embedder) -> StoreConfig {
    StoreConfig {
        embedding: e.contract().clone(),
        ..Default::default()
    }
}

fn concept(id: &str, name: &str, description: &str, prerequisites: &[&str]) -> NewConcept {
    NewConcept {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        prerequisites: prerequisites.iter().map(|p| p.to_string()).collect(),
        materials: vec!["ch1".into()],
    }
}

fn material() -> Vec<NewMaterial> {
    vec![NewMaterial {
        id: "ch1".into(),
        title: "Chapter 1".into(),
        source: "notes".into(),
    }]
}

fn maths() -> Vec<NewConcept> {
    vec![
        concept("fractions", "Fractions", "Parts of a whole", &[]),
        concept("division", "Division", "Splitting into equal groups", &[]),
        concept(
            "ratios",
            "Ratios",
            "Comparing two quantities",
            &["fractions", "division"],
        ),
        concept(
            "percent",
            "Percentages",
            "Ratios out of a hundred",
            &["ratios"],
        ),
        concept(
            "photosynthesis",
            "Photosynthesis",
            "How plants make sugar from light",
            &[],
        ),
    ]
}

fn count(conn: &mut Connection, q: &str) -> i64 {
    match conn.query(q).unwrap().rows[0][0] {
        Value::Int(n) => n,
        ref v => panic!("{v:?}"),
    }
}

fn ids(hits: &[embed::ConceptHit]) -> Vec<&str> {
    hits.iter().map(|h| h.id.as_str()).collect()
}

fn vector_of(e: &dyn Embedder, name: &str, description: &str) -> Vec<f32> {
    embed::embed(e, &[embed::concept_text(name, description)])
        .unwrap()
        .remove(0)
}

#[test]
fn embeddings_persist_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("guide.rl");
    let fake = HashEmbedder::new(64);
    let expected = vector_of(&fake, "Fractions", "Parts of a whole");
    {
        let (db, meta) = schema::open(&path, &config(&fake)).unwrap();
        assert_eq!(meta.embedding.model, HashEmbedder::MODEL);
        let mut c = db.connect().unwrap();
        let out = embed::add_concepts(&mut c, &fake, &material(), &maths(), NOW).unwrap();
        assert_eq!(out.added.new_concepts.len(), 5);
        let synced = out.embedded.unwrap();
        assert_eq!(synced.embedded.len(), 5);
        assert!(synced.skipped.is_empty());
        // Every concept has a vector, made from its name and description, unit length.
        assert_eq!(
            count(
                &mut c,
                "MATCH (c:Concept) WHERE c.embedding IS NOT NULL RETURN count(c)"
            ),
            5
        );
        let stored = embed::stored_embedding(&mut c, "fractions")
            .unwrap()
            .unwrap();
        assert_eq!(stored, expected);
        let norm: f32 = stored.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5, "{norm}");
        // Adding the same concepts again embeds nothing.
        let again = embed::add_concepts(&mut c, &fake, &material(), &maths(), NOW).unwrap();
        assert_eq!(again.added.existing_concepts.len(), 5);
        assert!(again.embedded.unwrap().embedded.is_empty());
    }
    // Reopen: the vectors, the index and the search all survive.
    {
        let (db, _) = schema::open(&path, &config(&fake)).unwrap();
        let mut c = db.connect().unwrap();
        assert_eq!(
            embed::stored_embedding(&mut c, "fractions").unwrap(),
            Some(expected.clone())
        );
        assert!(
            embed::sync_embeddings(&mut c, &fake)
                .unwrap()
                .embedded
                .is_empty(),
            "nothing to re-embed after a reopen"
        );
        let hits =
            embed::similar_concepts(&mut c, &fake, "Fractions: Parts of a whole", 3).unwrap();
        assert_eq!(hits[0].id, "fractions");
        assert!((hits[0].score - 1.0).abs() < 1e-6, "{hits:?}");
        assert_eq!(hits[0].similarity, Some(hits[0].score));
        let hits = embed::search_concepts(&mut c, &fake, "plants and light", 2).unwrap();
        assert_eq!(hits[0].id, "photosynthesis");
        assert!(hits[0].similarity.is_some() && hits[0].keyword_score.is_some());
    }
    // A read-only open (the dashboard) searches without writing.
    {
        let (db, meta) = schema::open_read_only(&path).unwrap();
        let mut c = db.connect().unwrap();
        meta.check_embedding(fake.contract()).unwrap();
        let hits = embed::search_concepts(&mut c, &fake, "equal groups", 1).unwrap();
        assert_eq!(ids(&hits), ["division"]);
    }
}

#[test]
fn model_mismatch_is_refused_with_a_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    // A store embedded with bge-small; an embedder of another model.
    let (db, _) = schema::open(dir.path().join("bge.rl"), &StoreConfig::default()).unwrap();
    let mut c = db.connect().unwrap();
    let other = HashEmbedder::new(384);
    let refused = |r: Result<()>| {
        let e = r.unwrap_err();
        assert!(
            matches!(&e, Error::EmbeddingMismatch { stored_model, model, .. }
                if stored_model == "BAAI/bge-small-en-v1.5" && model == HashEmbedder::MODEL),
            "{e:?}"
        );
        let msg = e.to_string();
        assert!(
            msg.contains("embedding contract mismatch")
                && msg.contains("BAAI/bge-small-en-v1.5")
                && msg.contains(HashEmbedder::MODEL),
            "{msg}"
        );
    };
    refused(embed::search_concepts(&mut c, &other, "fractions", 5).map(drop));
    refused(embed::similar_concepts(&mut c, &other, "fractions", 5).map(drop));
    refused(embed::sync_embeddings(&mut c, &other).map(drop));
    // add_concepts refuses before writing anything.
    refused(embed::add_concepts(&mut c, &other, &material(), &maths(), NOW).map(drop));
    assert_eq!(count(&mut c, "MATCH (c:Concept) RETURN count(c)"), 0);
    assert_eq!(count(&mut c, "MATCH (m:Material) RETURN count(m)"), 0);

    // Same model name, another dimension, metric or normalisation: refused too.
    let bge = EmbeddingContract::default();
    for contract in [
        EmbeddingContract {
            dim: 768,
            ..bge.clone()
        },
        EmbeddingContract {
            metric: "euclidean".into(),
            ..bge.clone()
        },
        EmbeddingContract {
            normalized: false,
            ..bge.clone()
        },
    ] {
        let e = embed::search_concepts(&mut c, &HashEmbedder::with_contract(contract), "x", 5)
            .unwrap_err();
        assert!(matches!(e, Error::EmbeddingMismatch { .. }), "{e:?}");
    }

    // The Cypher guard refuses another model's vectors even if the Rust check is skipped.
    let fake_bge = HashEmbedder::with_contract(bge.clone());
    graph::add_concepts(&mut c, &material(), &maths(), NOW).unwrap();
    let v = vector_of(&fake_bge, "Fractions", "Parts of a whole");
    let write = |c: &mut Connection, model: &str, v: &[f32]| {
        let row = Value::Map(Arc::new(
            [
                ("id", s("fractions")),
                ("name", s("Fractions")),
                ("description", s("Parts of a whole")),
                ("text", s("Fractions: Parts of a whole")),
                (
                    "embedding",
                    Value::List(Arc::new(
                        v.iter().map(|x| Value::Float(f64::from(*x))).collect(),
                    )),
                ),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        ));
        queries::VECTOR_SET_EMBEDDINGS.run(
            c,
            params([
                ("rows", Value::List(Arc::new(vec![row]))),
                ("model", s(model)),
                ("dim", Value::Int(384)),
                ("metric", s("cosine")),
                ("normalized", Value::Bool(true)),
            ]),
        )
    };
    assert!(matches!(
        write(&mut c, "other/model", &v),
        Err(Error::NotApplied {
            query: "vector_set_embeddings"
        })
    ));
    assert!(
        write(&mut c, &bge.model, &v[..383]).is_err(),
        "wrong length"
    );
    assert!(
        embed::stored_embedding(&mut c, "fractions")
            .unwrap()
            .is_none()
    );
    assert_eq!(write(&mut c, &bge.model, &v).unwrap().rows.len(), 1);
    assert!(
        embed::stored_embedding(&mut c, "fractions")
            .unwrap()
            .is_some()
    );
}

#[test]
fn missing_and_stale_vectors_are_backfilled() {
    let dir = tempfile::tempdir().unwrap();
    let fake = HashEmbedder::new(64);
    let (db, _) = schema::open(dir.path().join("g.rl"), &config(&fake)).unwrap();
    let mut c = db.connect().unwrap();
    // Added without an embedder (graph::add_concepts alone): no vectors, but keyword search finds them.
    graph::add_concepts(&mut c, &material(), &maths(), NOW).unwrap();
    assert!(
        embed::similar_concepts(&mut c, &fake, "fractions", 5)
            .unwrap()
            .is_empty()
    );
    let hits = embed::search_concepts(&mut c, &fake, "whole", 5).unwrap();
    assert_eq!(ids(&hits), ["fractions"]);
    assert_eq!(hits[0].similarity, None);
    assert!(hits[0].keyword_score.is_some());

    let synced = embed::sync_embeddings(&mut c, &fake).unwrap();
    assert_eq!(
        synced.embedded,
        [
            "division",
            "fractions",
            "percent",
            "photosynthesis",
            "ratios"
        ]
    );
    assert!(
        embed::sync_embeddings(&mut c, &fake)
            .unwrap()
            .embedded
            .is_empty()
    );

    // A rename makes that one vector stale; the next sync re-embeds only it.
    let before = embed::stored_embedding(&mut c, "division")
        .unwrap()
        .unwrap();
    queries::UPDATE_CONCEPT
        .run_applied(
            &mut c,
            params([
                ("id", s("division")),
                ("name", s("Long division")),
                ("description", s("Dividing large numbers step by step")),
            ]),
        )
        .unwrap();
    let synced = embed::sync_embeddings(&mut c, &fake).unwrap();
    assert_eq!(synced.embedded, ["division"]);
    let after = embed::stored_embedding(&mut c, "division")
        .unwrap()
        .unwrap();
    assert_ne!(before, after);
    assert_eq!(
        after,
        vector_of(
            &fake,
            "Long division",
            "Dividing large numbers step by step"
        )
    );

    // A vector made from text the concept no longer has is not written (a concurrent rename).
    let r = c
        .query_with_params(
            "MATCH (c:Concept {id: 'ratios'}) SET c.name = 'Ratio' RETURN c.id",
            Default::default(),
        )
        .unwrap();
    assert_eq!(r.rows.len(), 1);
    let synced = embed::sync_embeddings(&mut c, &fake).unwrap();
    assert_eq!(
        synced.embedded,
        ["ratios"],
        "renamed outside update_concept too"
    );
}

#[test]
fn a_vector_index_of_another_size_is_refused_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("g.rl");
    let fake = HashEmbedder::new(8);
    {
        let (db, _) = schema::open(&path, &config(&fake)).unwrap();
        let mut c = db.connect().unwrap();
        let r = queries::VECTOR_INDEX_CONFIG
            .run(&mut c, Default::default())
            .unwrap();
        assert_eq!(r.rows, vec![vec![Value::Int(8), s("COSINE")]]);
        c.query("DROP INDEX concept_embedding").unwrap();
        c.query(
            "CREATE VECTOR INDEX concept_embedding FOR (c:Concept) ON c.embedding \
             OPTIONS {indexConfig: {`vector.dimensions`: 4, `vector.similarity_function`: 'cosine'}}",
        )
        .unwrap();
    }
    let e = schema::open(&path, &config(&fake)).map(drop).unwrap_err();
    assert!(
        matches!(
            e,
            Error::VectorIndexMismatch {
                index_dim: 4,
                dim: 8,
                ..
            }
        ),
        "{e:?}"
    );
    assert!(e.to_string().contains("concept_embedding"), "{e}");
}

#[test]
fn search_is_bounded_and_takes_any_text() {
    let fake = HashEmbedder::new(32);
    let db = Database::open(":memory:").unwrap();
    let mut c = db.connect().unwrap();
    schema::apply(&mut c, &config(&fake)).unwrap();
    let many: Vec<NewConcept> = (0..70)
        .map(|i| NewConcept {
            id: format!("c{i:02}"),
            name: format!("Topic {i}"),
            description: "shared words in every topic".into(),
            ..Default::default()
        })
        .collect();
    embed::add_concepts(&mut c, &fake, &[], &many, NOW)
        .unwrap()
        .embedded
        .unwrap();
    let hits = embed::search_concepts(&mut c, &fake, "shared topic words", 1000).unwrap();
    assert_eq!(hits.len(), embed::MAX_RESULTS);
    let hits = embed::similar_concepts(&mut c, &fake, "shared topic words", 1000).unwrap();
    assert_eq!(hits.len(), embed::MAX_RESULTS);
    assert!(hits.windows(2).all(|w| w[0].score >= w[1].score));
    assert!(
        embed::search_concepts(&mut c, &fake, "topic", 0)
            .unwrap()
            .is_empty()
    );
    assert!(
        embed::search_concepts(&mut c, &fake, "   ", 5)
            .unwrap()
            .is_empty()
    );
    // Text the full-text parser would reject (operators, quotes, prefixes, wildcards, groups).
    for text in [
        "\"unclosed",
        "AND",
        "or not",
        "name: topic",
        "topic*",
        "(topic",
        "C++ && ||",
        "?!",
        &"topic ".repeat(5000),
    ] {
        let hits = embed::search_concepts(&mut c, &fake, text, 3)
            .unwrap_or_else(|e| panic!("{text:?}: {e}"));
        assert!(hits.len() <= 3);
    }
    assert_eq!(
        embed::keyword_query("C++ AND \"Ratios\": x*"),
        "c and ratios x"
    );
}

/// An embedder that breaks its contract: `embed` refuses its output.
struct Broken(EmbeddingContract, usize);
impl Embedder for Broken {
    fn contract(&self) -> &EmbeddingContract {
        &self.0
    }
    fn embed_texts(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|_| vec![0.5; self.1]).collect())
    }
}

#[test]
fn malformed_model_output_is_refused() {
    let contract = HashEmbedder::new(8).contract().clone();
    let e = embed::embed(&Broken(contract.clone(), 7), &["x".into()]).unwrap_err();
    assert!(matches!(e, Error::Embedding(_)), "{e:?}");
    assert!(embed::embed(&Broken(contract.clone(), 0), &["x".into()]).is_err());
    let v = embed::embed(&Broken(contract, 8), &["x".into()])
        .unwrap()
        .remove(0);
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-6, "normalised: {norm}");
}

fn real_model() -> FastEmbedder {
    let cache = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/fastembed-cache");
    FastEmbedder::with_cache_dir(cache).unwrap()
}

#[test]
#[ignore = "downloads BAAI/bge-small-en-v1.5 (about 130 MB) on first run"]
fn real_model_embeds_on_add_persists_and_refuses_other_stores() {
    let t = std::time::Instant::now();
    let model = real_model();
    println!("model load: {:?}", t.elapsed());
    assert_eq!(model.contract(), &EmbeddingContract::default());
    let texts: Vec<String> = (0..32)
        .map(|i| format!("Concept {i}: a short description of a study topic"))
        .collect();
    let t = std::time::Instant::now();
    embed::embed(&model, &texts[..1]).unwrap();
    println!("embed 1 text: {:?}", t.elapsed());
    let t = std::time::Instant::now();
    embed::embed(&model, &texts).unwrap();
    println!("embed 32 texts: {:?}", t.elapsed());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("guide.rl");
    {
        let (db, _) = schema::open(&path, &StoreConfig::default()).unwrap();
        let mut c = db.connect().unwrap();
        let out = embed::add_concepts(&mut c, &model, &material(), &maths(), NOW).unwrap();
        assert_eq!(out.embedded.unwrap().embedded.len(), 5);
        let v = embed::stored_embedding(&mut c, "ratios").unwrap().unwrap();
        assert_eq!(v.len(), 384);
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4, "{norm}");
    }
    {
        let (db, _) = schema::open(&path, &StoreConfig::default()).unwrap();
        let mut c = db.connect().unwrap();
        // No shared words with the concept: only the vector half can find it.
        let hits = embed::similar_concepts(&mut c, &model, "chlorophyll in leaves", 2).unwrap();
        assert_eq!(hits[0].id, "photosynthesis", "{hits:?}");
        let hits = embed::similar_concepts(&mut c, &model, "Ratio and proportion", 5).unwrap();
        assert_eq!(hits[0].id, "ratios", "{hits:?}");
        let hits = embed::search_concepts(&mut c, &model, "per cent", 3).unwrap();
        assert_eq!(hits[0].id, "percent", "{hits:?}");
    }
    // A store embedded with another model refuses the real one.
    let (db, _) = schema::open(
        dir.path().join("other.rl"),
        &config(&HashEmbedder::new(384)),
    )
    .unwrap();
    let mut c = db.connect().unwrap();
    let e = embed::search_concepts(&mut c, &model, "fractions", 3).unwrap_err();
    assert!(matches!(e, Error::EmbeddingMismatch { .. }), "{e}");
}
