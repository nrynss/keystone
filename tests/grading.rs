//! T2.1 acceptance: questions with keys fixed at creation, graded by Keystone (multiple choice,
//! numeric with tolerance, short exact), keys hidden until an answer is submitted, and model-graded
//! free text recorded as weaker evidence that never reaches mastery.

use keystone::grade::{
    self, Choice, Grader, Key, Kind, NewQuestion, Submitted, normalize_short, parse_numeric,
};
use keystone::queries::{self, params, s, str_list};
use keystone::relate::{Connection, Database, QueryResult, Value};
use keystone::schema::{self, StoreConfig};
use keystone::{Error, graph};

const NOW: &str = "2026-12-01T09:00:00Z";

struct Store {
    _dir: tempfile::TempDir,
    _db: Database,
    conn: Connection,
    next: usize,
}

fn store() -> Store {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = schema::open(dir.path().join("t.rl"), &StoreConfig::default()).unwrap();
    let mut conn = db.connect().unwrap();
    let concept = |id: &str| graph::NewConcept {
        id: id.into(),
        name: id.into(),
        description: "d".into(),
        ..Default::default()
    };
    graph::add_concepts(&mut conn, &[], &[concept("k"), concept("other")], NOW).unwrap();
    Store {
        _dir: dir,
        _db: db,
        conn,
        next: 0,
    }
}

fn col<'a>(r: &'a QueryResult, row: usize, name: &str) -> &'a Value {
    let i = r.header.columns.iter().position(|c| c == name).unwrap();
    &r.rows[row][i]
}

fn choice(id: &str, text: &str) -> Choice {
    Choice {
        id: id.into(),
        text: text.into(),
    }
}

fn question(id: &str, choices: Vec<Choice>, key: Key) -> NewQuestion {
    NewQuestion {
        id: id.into(),
        concept_id: "k".into(),
        prompt: format!("Prompt {id}"),
        choices,
        key,
    }
}

fn numeric(value: f64, tolerance: f64) -> Key {
    Key::Numeric { value, tolerance }
}

fn short(accepted: &[&str], case_sensitive: bool) -> Key {
    Key::ShortExact {
        accepted: accepted.iter().map(|a| a.to_string()).collect(),
        case_sensitive,
    }
}

impl Store {
    fn create(&mut self, q: NewQuestion) {
        grade::create_question(&mut self.conn, &q, NOW).unwrap();
    }

    fn submit(&mut self, question: &str, verbatim: &str) -> Result<Submitted, Error> {
        self.next += 1;
        let id = format!("a{}", self.next);
        grade::submit_answer(&mut self.conn, question, &id, verbatim, NOW)
    }

    fn correct(&mut self, question: &str, verbatim: &str) -> bool {
        let a = self.submit(question, verbatim).unwrap();
        assert_eq!(a.grader, Grader::Keystone);
        a.correct
            .expect("a Keystone-graded answer always has a result")
    }

    fn count(&mut self, q: &str) -> i64 {
        match self.conn.query(q).unwrap().rows[0][0] {
            Value::Int(n) => n,
            ref v => panic!("{v:?}"),
        }
    }

    fn answers(&mut self) -> i64 {
        self.count("MATCH (a:Answer) RETURN count(a)")
    }

    fn bad_answer(&mut self, question: &str, verbatim: &str) {
        let before = self.answers();
        assert!(
            matches!(
                self.submit(question, verbatim),
                Err(Error::BadAnswer { .. })
            ),
            "{question}: {verbatim:?} should be refused"
        );
        assert_eq!(self.answers(), before, "a refused answer was recorded");
    }
}

// Each kind ------------------------------------------------------------------------------------

#[test]
fn multiple_choice_is_graded_by_option_id() {
    let mut st = store();
    st.create(question(
        "q",
        vec![choice("a", "1/3"), choice("b", "1/2"), choice("c", "2/3")],
        Key::Mcq { choice: "b".into() },
    ));
    let q = grade::get_question(&mut st.conn, "q").unwrap();
    assert_eq!(q.kind, Kind::Mcq);
    assert_eq!(
        q.choices,
        vec![choice("a", "1/3"), choice("b", "1/2"), choice("c", "2/3")]
    );
    assert!(st.correct("q", "b"));
    // The id is trimmed and lower-cased.
    assert!(st.correct("q", "  B\n"));
    assert!(!st.correct("q", "a"));
    assert!(!st.correct("q", "c"));
    // Not an option (including the option's text): refused, nothing recorded.
    // Review round 1, item 5: option ids are ASCII; a non-ASCII answer is refused, even one that
    // Unicode lower-cases to an id (the Kelvin sign U+212A lower-cases to `k`).
    st.create(question(
        "kq",
        vec![choice("k", "Kelvin"), choice("c", "Celsius")],
        Key::Mcq { choice: "k".into() },
    ));
    assert!(st.correct("kq", "K"));
    st.bad_answer("kq", "\u{212a}");
    st.bad_answer("kq", "ｋ");
    for bad in ["d", "1/2", "b)", "a, b", "", "   ", "\u{212a}"] {
        st.bad_answer("q", bad);
    }
    let a = st.submit("q", " B ").unwrap();
    assert_eq!(a.key, Key::Mcq { choice: "b".into() });
    // The answer is stored verbatim.
    let r = queries::LIST_ANSWERS
        .run(&mut st.conn, Default::default())
        .unwrap();
    assert_eq!(col(&r, 0, "verbatim"), &s(" B "));
    assert_eq!(col(&r, 0, "grader"), &s("keystone"));
}

#[test]
fn numeric_is_graded_with_an_absolute_inclusive_tolerance() {
    let mut st = store();
    st.create(question("q", vec![], numeric(2.5, 0.1)));
    for (answer, want) in [
        ("2.5", true),
        // On the boundary, both sides: |2.6 - 2.5| is 0.10000000000000009 in binary floating
        // point, so a plain <= would mark the boundary wrong.
        ("2.6", true),
        ("2.4", true),
        ("2.60", true),
        (" 25e-1 ", true),
        ("+2.55", true),
        ("2.6000001", false),
        ("2.61", false),
        ("2.39", false),
        ("-2.5", false),
        ("0", false),
    ] {
        assert_eq!(st.correct("q", answer), want, "{answer}");
    }
    // Not a plain finite number: refused, nothing recorded.
    for bad in [
        "NaN", "nan", "inf", "-inf", "infinity", "1e999", "2.5 m", "2,5", "1,000", "5/2", "two",
        "0x10", "", "2.5.1",
    ] {
        st.bad_answer("q", bad);
    }
    let a = st.submit("q", "2.6").unwrap();
    assert_eq!(a.key, numeric(2.5, 0.1));

    // Tolerance 0 is exact; negative keys and large magnitudes work.
    st.create(question("exact", vec![], numeric(-3.0, 0.0)));
    assert!(st.correct("exact", "-3"));
    assert!(st.correct("exact", "-3.000"));
    assert!(!st.correct("exact", "-3.001"));
    st.create(question("big", vec![], numeric(6.02e23, 1e21)));
    assert!(st.correct("big", "6.03e23"));
    assert!(!st.correct("big", "6.04e23"));

    // Review round 1, item 1: tolerance 0 is exact equality, at any magnitude (a 1e-12 relative
    // allowance made 1e15 accept 1000000000001000).
    st.create(question("tight", vec![], numeric(1.0, 0.0)));
    assert!(st.correct("tight", "1"));
    assert!(st.correct("tight", "1.000"));
    assert!(!st.correct("tight", "1.0000000000001"));
    assert!(!st.correct("tight", "0.9999999999999999"));
    for (i, key) in [1e15, 2f64.powi(40), 123456789012345.0, 9007199254740992.0]
        .into_iter()
        .enumerate()
    {
        let id = format!("int{i}");
        st.create(question(&id, vec![], numeric(key, 0.0)));
        assert!(st.correct(&id, &format!("{key}")), "{key}");
        for near in [key - 1.0, key + 1.0, key + 2.0, key * (1.0 + 1e-13)] {
            if near != key {
                assert!(
                    !st.correct(&id, &format!("{near}")),
                    "{key} accepted {near}"
                );
            }
        }
    }
    assert!(!st.correct("int0", "1000000000001000"));
    assert!(!st.correct("int2", "123456789012346"));
    assert!(!st.correct("int2", "123456789012344"));
    // With a tolerance, the allowance stays within the rounding that conversion and subtraction
    // can introduce (2 to 4 ulps of the larger operand): 1e15 +/- 1 takes +1 but not +2, and
    // small keys gain nothing visible.
    st.create(question("big1", vec![], numeric(1e15, 1.0)));
    assert!(st.correct("big1", "1000000000000001"));
    assert!(st.correct("big1", "999999999999999"));
    assert!(!st.correct("big1", "1000000000000002"));
    assert!(!st.correct("big1", "999999999999998"));
    st.create(question("small", vec![], numeric(0.3, 1e-9)));
    assert!(st.correct("small", "0.300000001"));
    assert!(!st.correct("small", "0.3000000011"));
    // The documented reach of the allowance at large magnitude: 1e15 +/- 0.001 takes +0.25
    // (2 ulps), not +0.5.
    st.create(question("reach", vec![], numeric(1e15, 0.001)));
    assert!(st.correct("reach", "1000000000000000.25"));
    assert!(!st.correct("reach", "1000000000000000.5"));

    // Review round 2, item 1: at extreme magnitudes the difference or the widened bound
    // overflows to infinity, and inf <= inf must not mark an answer right.
    let max = f64::MAX;
    for (i, (key, tol, answer, want)) in [
        (max, 1.0, -max, false),
        (-max, 1.0, max, false),
        (max, 1e300, -max, false),
        (max, max, -max, false),
        // Finite difference, but |answer| + |key| overflows: still graded on the plain bound.
        (max, 1.0, max / 2.0, false),
        (max, max, 0.0, true),
        (max, 1.0, max, true),
        (-max, 0.0, -max, true),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("ext{i}");
        st.create(question(&id, vec![], numeric(key, tol)));
        assert_eq!(
            st.correct(&id, &format!("{answer:e}")),
            want,
            "key {key:e} tol {tol:e} answer {answer:e}"
        );
    }

    assert_eq!(parse_numeric(" 42 "), Some(42.0));
    assert_eq!(parse_numeric(".5"), Some(0.5));
    assert_eq!(parse_numeric("1e999"), None);
    assert_eq!(parse_numeric("NaN"), None);
}

#[test]
fn short_exact_normalises_whitespace_and_case() {
    let mut st = store();
    st.create(question(
        "q",
        vec![],
        short(&["Photosynthesis", "  light   reaction "], false),
    ));
    for (answer, want) in [
        ("Photosynthesis", true),
        ("photosynthesis", true),
        ("  PHOTOSYNTHESIS\t", true),
        ("light reaction", true),
        ("Light\n  Reaction", true),
        ("lightreaction", false),
        ("photosynthesis.", false),
        ("photo synthesis", false),
        ("photosynthesis and more", false),
    ] {
        assert_eq!(st.correct("q", answer), want, "{answer:?}");
    }
    st.bad_answer("q", "   ");
    let a = st.submit("q", "x").unwrap();
    assert_eq!(
        a.key,
        short(&["Photosynthesis", "  light   reaction "], false),
        "the key is shown as written"
    );

    // Case-sensitive: CO is carbon monoxide, Co is cobalt.
    st.create(question("cs", vec![], short(&["Co"], true)));
    assert!(st.correct("cs", " Co "));
    assert!(!st.correct("cs", "CO"));
    assert!(!st.correct("cs", "co"));

    // Unicode lower-casing, no accent folding.
    st.create(question("u", vec![], short(&["Ångström"], false)));
    assert!(st.correct("u", "ÅNGSTRÖM"));
    assert!(!st.correct("u", "angstrom"));

    // Review round 1, item 4: NFC on both sides, so precomposed and decomposed forms match.
    let precomposed = "caf\u{e9}";
    let decomposed = "cafe\u{301}";
    st.create(question("nfc1", vec![], short(&[precomposed], false)));
    st.create(question("nfc2", vec![], short(&[decomposed], true)));
    assert!(st.correct("nfc1", decomposed));
    assert!(st.correct("nfc1", "CAFE\u{301}"));
    assert!(st.correct("nfc2", precomposed));
    assert_eq!(normalize_short(decomposed, true), precomposed);
    // Lower-casing, not case folding (documented): ß stays ß, ẞ becomes ß, İ becomes i + dot.
    st.create(question("sz", vec![], short(&["Straße"], false)));
    assert!(st.correct("sz", "STRAẞE"));
    assert!(!st.correct("sz", "STRASSE"));
    st.create(question("idot", vec![], short(&["istanbul"], false)));
    assert!(!st.correct("idot", "İstanbul"));
    assert!(st.correct("idot", "Istanbul"));
    assert_eq!(normalize_short("İ", false), "i\u{307}");

    assert_eq!(normalize_short("  A \t b\n\nC ", false), "a b c");
    assert_eq!(normalize_short("  A \t b\n\nC ", true), "A b C");
}

#[test]
fn free_text_is_recorded_for_the_model_and_graded_once() {
    let mut st = store();
    st.create(question(
        "q",
        vec![],
        Key::FreeText {
            rubric: "Mentions chlorophyll and light".into(),
        },
    ));
    let a = st.submit("q", "Plants use light").unwrap();
    assert_eq!(a.grader, Grader::Model);
    assert_eq!(a.correct, None);
    assert_eq!(a.kind, Kind::FreeText);
    assert_eq!(
        a.key,
        Key::FreeText {
            rubric: "Mentions chlorophyll and light".into()
        }
    );
    grade::grade_free_text(&mut st.conn, &a.id, false, NOW).unwrap();
    // Graded once: a second grade is refused and the first one kept.
    assert!(matches!(
        grade::grade_free_text(&mut st.conn, &a.id, true, NOW),
        Err(Error::NotApplied { .. })
    ));
    let r = queries::LIST_ANSWERS
        .run(&mut st.conn, Default::default())
        .unwrap();
    assert_eq!(col(&r, 0, "correct"), &Value::Bool(false));
    assert_eq!(col(&r, 0, "grader"), &s("model"));
    // Only free-text answers take a model grade.
    st.create(question("n", vec![], numeric(1.0, 0.0)));
    let k = st.submit("n", "2").unwrap();
    assert!(matches!(
        grade::grade_free_text(&mut st.conn, &k.id, true, NOW),
        Err(Error::NotApplied { .. })
    ));
    assert!(matches!(
        grade::grade_free_text(&mut st.conn, "nope", true, NOW),
        Err(Error::NotApplied { .. })
    ));
    // The Keystone grade (2 is wrong) is untouched.
    let r = queries::LIST_ANSWERS
        .run(&mut st.conn, Default::default())
        .unwrap();
    assert_eq!(col(&r, 0, "id"), &s(&k.id));
    assert_eq!(col(&r, 0, "correct"), &Value::Bool(false));
    assert_eq!(col(&r, 0, "grader"), &s("keystone"));
    st.bad_answer("q", " \n ");
}

// Creating questions ---------------------------------------------------------------------------

#[test]
fn invalid_questions_are_refused_and_write_nothing() {
    let mut st = store();
    let two = || vec![choice("a", "A"), choice("b", "B")];
    let mut cases = vec![
        question("q", vec![], numeric(f64::NAN, 0.1)),
        question("q", vec![], numeric(f64::INFINITY, 0.1)),
        question("q", vec![], numeric(1.0, -0.1)),
        question("q", vec![], numeric(1.0, f64::NAN)),
        question("q", vec![], numeric(1.0, f64::INFINITY)),
        question("q", two(), numeric(1.0, 0.1)),
        question("q", vec![choice("a", "A")], Key::Mcq { choice: "a".into() }),
        question("q", two(), Key::Mcq { choice: "c".into() }),
        question("q", two(), Key::Mcq { choice: "A".into() }),
        question(
            "q",
            vec![choice("a", "A"), choice("a", "B")],
            Key::Mcq { choice: "a".into() },
        ),
        question(
            "q",
            vec![choice("A", "A"), choice("b", "B")],
            Key::Mcq { choice: "b".into() },
        ),
        question(
            "q",
            vec![choice("a b", "A"), choice("b", "B")],
            Key::Mcq { choice: "b".into() },
        ),
        question(
            "q",
            vec![choice("a", " "), choice("b", "B")],
            Key::Mcq { choice: "b".into() },
        ),
        question("q", vec![], short(&[], false)),
        question("q", vec![], short(&["ok", "  "], false)),
        question(
            "q",
            vec![],
            Key::FreeText {
                rubric: " \n".into(),
            },
        ),
    ];
    let mut no_prompt = question("q", vec![], numeric(1.0, 0.1));
    no_prompt.prompt = "  ".into();
    cases.push(no_prompt);
    for q in cases {
        let err = grade::create_question(&mut st.conn, &q, NOW).unwrap_err();
        assert!(matches!(err, Error::BadQuestion { .. }), "{q:?}: {err}");
    }
    let mut unknown = question("q", vec![], numeric(1.0, 0.1));
    unknown.concept_id = "nope".into();
    assert!(matches!(
        grade::create_question(&mut st.conn, &unknown, NOW),
        Err(Error::UnknownConcept(c)) if c == "nope"
    ));
    assert_eq!(st.count("MATCH (q:Question) RETURN count(q)"), 0);
    assert_eq!(st.count("MATCH (k:AnswerKey) RETURN count(k)"), 0);

    // The Cypher guards hold on their own, bypassing Rust.
    let raw = |st: &mut Store, q: queries::Query, extra: Vec<(&str, Value)>| {
        let mut p = params([
            ("id", s("raw")),
            ("concept_id", s("k")),
            ("prompt", s("p")),
            ("now", s(NOW)),
        ]);
        for (k, v) in extra {
            p.insert(k.into(), v);
        }
        st.conn
            .query_with_params(q.text, p)
            .unwrap()
            .rows
            .is_empty()
    };
    for (value, tolerance) in [
        (f64::NAN, 0.1),
        (f64::INFINITY, 0.1),
        (f64::NEG_INFINITY, 0.1),
        (1.0, -0.1),
        (1.0, f64::NAN),
        (1.0, f64::INFINITY),
    ] {
        assert!(raw(
            &mut st,
            queries::QUESTIONS_CREATE_NUMERIC,
            vec![
                ("key_value", Value::Float(value)),
                ("key_tolerance", Value::Float(tolerance))
            ]
        ));
    }
    for (ids, texts, key) in [
        (vec!["a", "a"], vec!["A", "B"], "a"),
        (vec!["a", "b"], vec!["A", "B"], "c"),
        (vec!["a"], vec!["A"], "a"),
        (vec!["a", "b"], vec!["A"], "a"),
    ] {
        assert!(raw(
            &mut st,
            queries::QUESTIONS_CREATE_MCQ,
            vec![
                ("choice_ids", str_list(ids)),
                ("choices", str_list(texts)),
                ("key_choice", s(key)),
            ]
        ));
    }
    assert!(raw(
        &mut st,
        queries::QUESTIONS_CREATE_SHORT_EXACT,
        vec![
            ("key_accepted", str_list([])),
            ("key_normalized", str_list([])),
            ("key_case_sensitive", Value::Bool(false)),
        ]
    ));
    assert!(raw(
        &mut st,
        queries::QUESTIONS_CREATE_FREE_TEXT,
        vec![("key_rubric", s("  "))]
    ));
    assert_eq!(st.count("MATCH (q:Question) RETURN count(q)"), 0);

    // A repeated id fails on the uniqueness constraint, and the first question is kept.
    st.create(question("q", vec![], numeric(1.0, 0.1)));
    assert!(matches!(
        grade::create_question(&mut st.conn, &question("q", vec![], numeric(9.0, 0.1)), NOW),
        Err(Error::Relate(_))
    ));
    assert!(st.correct("q", "1"));
}

// Keys hidden until an answer is submitted -----------------------------------------------------

#[test]
fn keys_are_hidden_until_the_question_is_answered() {
    let mut st = store();
    st.create(question(
        "mcq",
        vec![choice("a", "A"), choice("b", "B")],
        Key::Mcq { choice: "a".into() },
    ));
    st.create(question("num", vec![], numeric(7.0, 0.5)));
    st.create(question("short", vec![], short(&["Paris"], false)));
    st.create(question("ft", vec![], Key::FreeText { rubric: "r".into() }));
    let ids = ["mcq", "num", "short", "ft"];
    for id in ids {
        assert!(
            matches!(grade::reveal_key(&mut st.conn, id), Err(Error::KeyHidden(q)) if q == id),
            "{id}"
        );
        let r = queries::READ_QUESTION_KEY
            .run(&mut st.conn, params([("id", s(id))]))
            .unwrap();
        assert!(r.rows.is_empty(), "{id}: key returned before an answer");
        // get_question has no key column at all.
        let r = queries::GET_QUESTION
            .run(&mut st.conn, params([("id", s(id))]))
            .unwrap();
        assert!(
            !r.header.columns.iter().any(|c| c.starts_with("key")),
            "{:?}",
            r.header.columns
        );
    }
    assert!(matches!(
        grade::reveal_key(&mut st.conn, "nope"),
        Err(Error::UnknownQuestion(_))
    ));
    // A refused answer reveals nothing.
    st.bad_answer("num", "seven");
    assert!(matches!(
        grade::reveal_key(&mut st.conn, "num"),
        Err(Error::KeyHidden(_))
    ));

    // Answering one question reveals that key only, wrong answers included.
    let a = st.submit("num", "9").unwrap();
    assert_eq!(a.correct, Some(false));
    assert_eq!(a.key, numeric(7.0, 0.5));
    assert_eq!(
        grade::reveal_key(&mut st.conn, "num").unwrap(),
        numeric(7.0, 0.5)
    );
    for id in ["mcq", "short", "ft"] {
        assert!(matches!(
            grade::reveal_key(&mut st.conn, id),
            Err(Error::KeyHidden(_))
        ));
    }
    for (id, answer, key) in [
        ("mcq", "b", Key::Mcq { choice: "a".into() }),
        ("short", "paris", short(&["Paris"], false)),
        ("ft", "something", Key::FreeText { rubric: "r".into() }),
    ] {
        let a = st.submit(id, answer).unwrap();
        assert_eq!(a.key, key, "{id}");
        assert_eq!(grade::reveal_key(&mut st.conn, id).unwrap(), key, "{id}");
    }
    assert!(matches!(
        grade::submit_answer(&mut st.conn, "nope", "x", "1", NOW),
        Err(Error::UnknownQuestion(_))
    ));
}

// Free text is never mastery evidence ----------------------------------------------------------

#[test]
fn free_text_answers_are_kept_out_of_mastery_evidence() {
    let mut st = store();
    st.create(question("num", vec![], numeric(1.0, 0.0)));
    st.create(question("ft", vec![], Key::FreeText { rubric: "r".into() }));
    let k = st.submit("num", "1").unwrap();
    let f = st.submit("ft", "an essay").unwrap();
    // Even graded correct, the free-text answer is not evidence.
    grade::grade_free_text(&mut st.conn, &f.id, true, NOW).unwrap();

    let evidence = |st: &mut Store| -> Vec<Value> {
        let r = queries::QUESTIONS_EVIDENCE
            .run(&mut st.conn, params([("concept_id", s("k"))]))
            .unwrap();
        (0..r.rows.len())
            .map(|i| col(&r, i, "id").clone())
            .collect()
    };
    assert_eq!(evidence(&mut st), vec![s(&k.id)]);

    // A mastery change that names it links only the Keystone-graded answer.
    let change = |id: &str, to: &str, ev: &[&str]| {
        params([
            ("id", s(id)),
            ("concept_id", s("k")),
            ("to", s(to)),
            ("at", s(NOW)),
            ("reason", s("r")),
            ("evidence", str_list(ev.iter().copied())),
            ("score", Value::Int(1)),
            ("distinct_questions", Value::Int(1)),
            ("distinct_days", Value::Int(1)),
            ("spread_met", Value::Bool(false)),
            ("cooldown_until", Value::Null),
        ])
    };
    let r = queries::RECORD_MASTERY_CHANGE
        .run(&mut st.conn, change("m1", "seen", &[&k.id, &f.id]))
        .unwrap();
    assert_eq!(col(&r, 0, "linked"), &Value::Int(1));
    // Free text alone links nothing: it cannot be the evidence for a promotion.
    let r = queries::RECORD_MASTERY_CHANGE
        .run(&mut st.conn, change("m2", "practising", &[&f.id]))
        .unwrap();
    assert_eq!(col(&r, 0, "linked"), &Value::Int(0));
    assert_eq!(
        st.count(
            "MATCH (:MasteryChange)-[:EVIDENCE]->(a:Answer) WHERE a.grader = 'model' \
             RETURN count(a)"
        ),
        0
    );
    // The answer log still has both, each with its grader of record.
    let r = queries::LIST_ANSWERS
        .run(&mut st.conn, Default::default())
        .unwrap();
    let graders: Vec<_> = (0..r.rows.len())
        .map(|i| (col(&r, i, "id").clone(), col(&r, i, "grader").clone()))
        .collect();
    assert_eq!(
        graders,
        vec![(s(&f.id), s("model")), (s(&k.id), s("keystone"))]
    );
    // And nothing lets a caller write a Keystone grade for free text or a model grade for a
    // question Keystone grades: the grader is set by the query, from the question's kind.
    assert_eq!(
        st.count(
            "MATCH (a:Answer)-[:ANSWERS]->(q:Question) \
             WHERE (a.grader = 'keystone') = (q.kind = 'free_text') RETURN count(a)"
        ),
        0
    );
}

#[test]
fn every_answer_records_verbatim_time_day_and_grader() {
    let dir = tempfile::tempdir().unwrap();
    let config = StoreConfig {
        timezone: "Asia/Kolkata".into(),
        ..Default::default()
    };
    let (db, _) = schema::open(dir.path().join("t.rl"), &config).unwrap();
    let mut conn = db.connect().unwrap();
    graph::add_concepts(
        &mut conn,
        &[],
        &[graph::NewConcept {
            id: "k".into(),
            name: "k".into(),
            description: "d".into(),
            ..Default::default()
        }],
        NOW,
    )
    .unwrap();
    grade::create_question(&mut conn, &question("q", vec![], numeric(4.0, 0.0)), NOW).unwrap();
    let at = "2026-12-01T18:45:00.5Z";
    let a = grade::submit_answer(&mut conn, "q", "a1", "  4.0 ", at).unwrap();
    assert_eq!(a.day, "2026-12-02");
    assert_eq!(a.seq, 1);
    let r = queries::LIST_ANSWERS
        .run(&mut conn, Default::default())
        .unwrap();
    assert_eq!(col(&r, 0, "verbatim"), &s("  4.0 "));
    assert_eq!(col(&r, 0, "grader"), &s("keystone"));
    assert_eq!(col(&r, 0, "correct"), &Value::Bool(true));
    assert_eq!(col(&r, 0, "day"), &s("2026-12-02"));
    assert!(format!("{:?}", col(&r, 0, "answered_at")).contains("2026-12-01T18:45:00.5"));
    // A bad time is refused before anything is written.
    assert!(matches!(
        grade::submit_answer(&mut conn, "q", "a2", "4", "2026-12-01T18:45Z"),
        Err(Error::BadTimestamp { .. })
    ));
    assert!(matches!(
        grade::submit_answer(&mut conn, "q", "a2", "4", "2026-12-01T18:45:00+05:30"),
        Err(Error::BadTimestamp { .. })
    ));
    // A repeated answer id fails on the uniqueness constraint.
    assert!(matches!(
        grade::submit_answer(&mut conn, "q", "a1", "4", NOW),
        Err(Error::Relate(_))
    ));
    let r = queries::LIST_ANSWERS
        .run(&mut conn, Default::default())
        .unwrap();
    assert_eq!(r.rows.len(), 1);
}
