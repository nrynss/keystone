//! `keystone simulate`: replays a seeded, simulated study history into a fresh store.
//!
//! A simulated student works through a built-in algebra curriculum for weeks, using only the
//! public write and read APIs a real student hits ([`crate::graph`], [`crate::grade`],
//! [`crate::mastery`], [`crate::study`]). Nothing is written raw, so the history exercises the
//! same grading, ladder, cooldown and review rules as a live store. It is used to tune the
//! ladder numbers and to build the sample guide.
//!
//! # Reproducibility
//!
//! * **Event time is simulated.** Every timestamp passed to the store is computed from
//!   [`START`] plus an offset, never read from the clock.
//! * **One PRNG** ([`Rng`], SplitMix64) seeded from [`SimConfig::seed`] makes every random
//!   choice. Nothing iterates a `HashMap`; answer and mastery-change ids come from counters.
//! * [`canonical_dump`] renders the store's contents as text, sorted and complete; two runs with
//!   the same seed (and days and timezone) give byte-identical dumps. The one thing it leaves
//!   out is `Meta.created_at`, which [`crate::schema::apply`] stamps from the wall clock when a
//!   store file is created.
//!
//! # The student
//!
//! Each concept has a `skill` (what the student has learnt, rising with every answer, right or
//! wrong, since the key is shown afterwards) and a memory `stability` in days. The chance of a
//! right answer is a guess floor (25% for multiple choice, 2% otherwise) plus the rest of the way
//! to 96% scaled by `skill * exp(-gap / stability)`, where `gap` is the time since the concept
//! was last practised. Practice after a gap of half a day or more multiplies `stability` (the
//! spacing effect); practice inside a day barely does. So cramming one concept does not make it
//! last, and a mastered concept that is reviewed late can be answered wrongly: a slip.
//!
//! Sessions happen on some days, not others (a day is skipped with probability 0.45, and one
//! holiday of 5 to 9 days falls in weeks 3 to 4). In a session the student first lets overdue
//! mastered concepts become `due` ([`mastery::apply_due_reviews`]), then makes several visits.
//! A visit asks [`study::next_to_study`], follows its first suggestion 65% of the time (else the
//! second or third), and answers 2 or 3 questions on that concept. Now and then the student also
//! writes a free-text explanation, which is recorded and graded by the "model" but never counts
//! as mastery evidence.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::path::Path;

use jiff::Timestamp;
use relate::{Connection, QueryResult};

use crate::grade::{self, Choice, Key, NewQuestion};
use crate::graph::{self, NewConcept, NewMaterial};
use crate::mastery::{self, Status};
use crate::queries::{self, params, s};
use crate::schema::{self, StoreConfig};
use crate::study;
use crate::{Error, Result, time};

/// The seed `keystone simulate` uses when none is given. Chosen so that the default run shows
/// every rung, a slip and a due review (a test checks).
pub const DEFAULT_SEED: u64 = 27;
/// The default number of simulated days.
pub const DEFAULT_DAYS: u32 = 56;
/// The most days a run may simulate (keeps the run time bounded and the years in range).
pub const MAX_DAYS: u32 = 1000;
/// Simulated day 0, midnight UTC (a Monday).
pub const START: &str = "2026-09-07T00:00:00Z";

/// The ladder's rungs in order, for counts and reports.
pub const RUNGS: [Status; 6] = [
    Status::NotStarted,
    Status::Seen,
    Status::Practising,
    Status::Mastered,
    Status::Slipped,
    Status::Due,
];

/// What to simulate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimConfig {
    pub seed: u64,
    /// Days of study before the final review check.
    pub days: u32,
    /// The student's IANA timezone (decides each answer's local day).
    pub timezone: String,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            seed: DEFAULT_SEED,
            days: DEFAULT_DAYS,
            timezone: "UTC".to_string(),
        }
    }
}

// PRNG ----------------------------------------------------------------------------------------

/// SplitMix64: a tiny, well-mixed generator that works for every seed, including 0.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `0..n` (`n > 0`).
    pub fn below(&mut self, n: usize) -> usize {
        (self.unit() * n as f64) as usize
    }

    /// True with probability `p`.
    pub fn chance(&mut self, p: f64) -> bool {
        self.unit() < p
    }
}

// Curriculum ----------------------------------------------------------------------------------

/// A question plus what the simulated student answers when right and when wrong. The wrong
/// answers are valid for the kind (an option id, a number, a word), so they are graded wrong, not
/// refused. Free-text questions have no wrong answers.
#[derive(Debug, Clone)]
pub struct SimQuestion {
    pub question: NewQuestion,
    pub right: String,
    pub wrong: Vec<String>,
}

/// The built-in curriculum: one material, its concepts, and their questions.
#[derive(Debug, Clone)]
pub struct Curriculum {
    pub material: NewMaterial,
    pub concepts: Vec<NewConcept>,
    pub questions: Vec<SimQuestion>,
}

fn concept(id: &str, name: &str, description: &str, prerequisites: &[&str]) -> NewConcept {
    NewConcept {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        prerequisites: prerequisites.iter().map(|p| p.to_string()).collect(),
        materials: vec!["algebra-1".into()],
    }
}

fn mcq(concept: &str, n: u32, prompt: &str, options: &[&str], right: usize) -> SimQuestion {
    let ids: Vec<String> = (0..options.len())
        .map(|i| ((b'a' + i as u8) as char).to_string())
        .collect();
    SimQuestion {
        question: NewQuestion {
            id: format!("{concept}-{n}"),
            concept_id: concept.into(),
            prompt: prompt.into(),
            choices: ids
                .iter()
                .zip(options)
                .map(|(id, text)| Choice {
                    id: id.clone(),
                    text: text.to_string(),
                })
                .collect(),
            key: Key::Mcq {
                choice: ids[right].clone(),
            },
        },
        right: ids[right].clone(),
        wrong: ids
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != right)
            .map(|(_, id)| id.clone())
            .collect(),
    }
}

fn numeric(concept: &str, n: u32, prompt: &str, right: &str, wrong: &[&str]) -> SimQuestion {
    SimQuestion {
        question: NewQuestion {
            id: format!("{concept}-{n}"),
            concept_id: concept.into(),
            prompt: prompt.into(),
            choices: vec![],
            key: Key::Numeric {
                value: right.parse().expect("a number"),
                tolerance: 0.0,
            },
        },
        right: right.into(),
        wrong: wrong.iter().map(|w| w.to_string()).collect(),
    }
}

fn short(concept: &str, n: u32, prompt: &str, accepted: &[&str], wrong: &[&str]) -> SimQuestion {
    SimQuestion {
        question: NewQuestion {
            id: format!("{concept}-{n}"),
            concept_id: concept.into(),
            prompt: prompt.into(),
            choices: vec![],
            key: Key::ShortExact {
                accepted: accepted.iter().map(|a| a.to_string()).collect(),
                case_sensitive: false,
            },
        },
        right: accepted[0].into(),
        wrong: wrong.iter().map(|w| w.to_string()).collect(),
    }
}

fn free_text(concept: &str, n: u32, prompt: &str, rubric: &str, sample: &str) -> SimQuestion {
    SimQuestion {
        question: NewQuestion {
            id: format!("{concept}-{n}"),
            concept_id: concept.into(),
            prompt: prompt.into(),
            choices: vec![],
            key: Key::FreeText {
                rubric: rubric.into(),
            },
        },
        right: sample.into(),
        wrong: vec![],
    }
}

/// The built-in algebra curriculum: 13 concepts, six levels deep, with Keystone-graded questions
/// of every kind and a few free-text ones.
pub fn curriculum() -> Curriculum {
    let concepts = vec![
        concept(
            "arith",
            "Arithmetic",
            "Adding, subtracting, multiplying and dividing whole numbers",
            &[],
        ),
        concept(
            "fractions",
            "Fractions",
            "Parts of a whole: numerator over denominator",
            &["arith"],
        ),
        concept(
            "exponents",
            "Exponents",
            "Repeated multiplication written as a power",
            &["arith"],
        ),
        concept(
            "decimals",
            "Decimals",
            "Fractions written in base ten",
            &["fractions"],
        ),
        concept(
            "ratios",
            "Ratios",
            "Comparing two quantities by division",
            &["fractions"],
        ),
        concept(
            "percent",
            "Percentages",
            "Ratios out of one hundred",
            &["decimals", "ratios"],
        ),
        concept(
            "expressions",
            "Algebraic expressions",
            "Letters standing for numbers",
            &["arith", "exponents"],
        ),
        concept(
            "equations",
            "Solving equations",
            "Finding the value that makes both sides equal",
            &["expressions", "fractions"],
        ),
        concept(
            "linear",
            "Linear functions",
            "Slope and intercept of y = mx + b",
            &["equations", "ratios"],
        ),
        concept(
            "graphs",
            "Graphing lines",
            "Plotting and reading straight lines",
            &["linear"],
        ),
        concept(
            "systems",
            "Systems of equations",
            "Two equations solved together",
            &["graphs", "equations"],
        ),
        concept(
            "quadratics",
            "Quadratics",
            "Equations and graphs with a squared term",
            &["equations", "exponents"],
        ),
        concept(
            "word",
            "Word problems",
            "Turning a story into an equation",
            &["percent", "equations"],
        ),
    ];
    let questions = vec![
        mcq("arith", 1, "What is 7 x 8?", &["54", "56", "64", "48"], 1),
        numeric("arith", 2, "Compute 144 / 12.", "12", &["14", "11", "10"]),
        numeric(
            "arith",
            3,
            "Compute 17 + 26 - 9.",
            "34",
            &["52", "33", "35"],
        ),
        short(
            "arith",
            4,
            "Which operation undoes addition?",
            &["subtraction"],
            &["multiplication", "division"],
        ),
        mcq(
            "fractions",
            1,
            "Which fraction equals 2/4?",
            &["1/3", "1/2", "2/3", "3/4"],
            1,
        ),
        numeric(
            "fractions",
            2,
            "Compute 3/4 - 1/4 as a decimal.",
            "0.5",
            &["0.25", "1", "0.75"],
        ),
        short(
            "fractions",
            3,
            "What is the top number of a fraction called?",
            &["numerator"],
            &["denominator", "quotient"],
        ),
        numeric(
            "fractions",
            4,
            "Write 12/16 in lowest terms, then as a decimal.",
            "0.75",
            &["0.8", "0.25", "1.33"],
        ),
        numeric("exponents", 1, "Compute 2^5.", "32", &["10", "25", "16"]),
        mcq(
            "exponents",
            2,
            "For x not zero, x^0 equals what?",
            &["0", "x", "1", "undefined"],
            2,
        ),
        short(
            "exponents",
            3,
            "In 3^4, what is the 4 called?",
            &["exponent", "power"],
            &["base", "product"],
        ),
        numeric("decimals", 1, "Compute 2.5 x 4.", "10", &["8", "6.5", "1"]),
        mcq(
            "decimals",
            2,
            "Which is the largest?",
            &["0.3", "0.25", "0.35", "0.09"],
            2,
        ),
        numeric(
            "decimals",
            3,
            "Round 3.14159 to two decimal places.",
            "3.14",
            &["3.15", "3.1", "3.142"],
        ),
        numeric(
            "ratios",
            1,
            "A ratio is 3:5. If the first part is 12, what is the second?",
            "20",
            &["15", "36", "7"],
        ),
        mcq(
            "ratios",
            2,
            "Which ratio is equivalent to 2:3?",
            &["4:6", "3:2", "2:6", "5:6"],
            0,
        ),
        numeric(
            "ratios",
            3,
            "A recipe uses 2 cups of flour for 3 eggs. How many cups for 9 eggs?",
            "6",
            &["4", "9", "3"],
        ),
        numeric(
            "percent",
            1,
            "What is 20% of 150?",
            "30",
            &["20", "15", "75"],
        ),
        mcq(
            "percent",
            2,
            "Taking 50% of a number is the same as what?",
            &["doubling it", "halving it", "squaring it", "adding 50"],
            1,
        ),
        numeric(
            "percent",
            3,
            "A 40 dollar shirt is 25% off. What is the sale price in dollars?",
            "30",
            &["10", "35", "25"],
        ),
        mcq(
            "expressions",
            1,
            "Simplify 3x + 2x.",
            &["5x", "6x", "5x^2", "x"],
            0,
        ),
        numeric(
            "expressions",
            2,
            "Evaluate 2x + 3 when x = 4.",
            "11",
            &["9", "14", "24"],
        ),
        short(
            "expressions",
            3,
            "What is a letter that stands for an unknown number called?",
            &["variable"],
            &["constant", "coefficient"],
        ),
        free_text(
            "expressions",
            4,
            "Explain why 3x + 2x is 5x.",
            "Both terms count copies of x, so the counts add",
            "There are three x and then two more x, which makes five x.",
        ),
        numeric(
            "equations",
            1,
            "Solve 3x + 5 = 20 for x.",
            "5",
            &["15", "6", "25"],
        ),
        numeric("equations", 2, "Solve x / 2 = 7.", "14", &["3.5", "9", "5"]),
        mcq(
            "equations",
            3,
            "To solve x + 9 = 14, what do you do?",
            &[
                "add 9 to both sides",
                "subtract 9 from both sides",
                "multiply both sides by 9",
                "divide both sides by 9",
            ],
            1,
        ),
        numeric(
            "equations",
            4,
            "Solve 2(x - 3) = 10.",
            "8",
            &["13", "5", "2"],
        ),
        free_text(
            "equations",
            5,
            "How do you check a solution to an equation?",
            "Substitute it back and see both sides agree",
            "Put the value back in for x and check both sides come out equal.",
        ),
        numeric(
            "linear",
            1,
            "What is the slope of y = 3x + 2?",
            "3",
            &["2", "5", "1"],
        ),
        numeric(
            "linear",
            2,
            "What is the y-intercept of y = 3x + 2?",
            "2",
            &["3", "5", "0"],
        ),
        mcq(
            "linear",
            3,
            "Which line has slope 0?",
            &[
                "a vertical line",
                "a horizontal line",
                "a steep line",
                "a curved line",
            ],
            1,
        ),
        numeric(
            "graphs",
            1,
            "On y = 3x + 2, what is y when x = 2?",
            "8",
            &["6", "7", "10"],
        ),
        mcq(
            "graphs",
            2,
            "Where a line crosses the y-axis is called what?",
            &["x-intercept", "y-intercept", "origin", "vertex"],
            1,
        ),
        short(
            "graphs",
            3,
            "What is rise over run called?",
            &["slope", "gradient"],
            &["intercept", "area"],
        ),
        free_text(
            "graphs",
            4,
            "How would you sketch y = 2x - 1?",
            "Plot (0, -1), then go up 2 for each 1 across",
            "Start at minus one on the y-axis and climb two for every step right.",
        ),
        numeric(
            "systems",
            1,
            "Solve x + y = 10 and x - y = 2. What is x?",
            "6",
            &["4", "8", "2"],
        ),
        numeric(
            "systems",
            2,
            "For the same system, what is y?",
            "4",
            &["6", "2", "12"],
        ),
        mcq(
            "systems",
            3,
            "On a graph, the solution of a system is where the lines do what?",
            &["run parallel", "intersect", "stand vertical", "stop"],
            1,
        ),
        numeric(
            "quadratics",
            1,
            "What is the larger root of x^2 - 5x + 6 = 0?",
            "3",
            &["2", "6", "5"],
        ),
        mcq(
            "quadratics",
            2,
            "The graph of y = x^2 is a what?",
            &["line", "parabola", "circle", "hyperbola"],
            1,
        ),
        numeric(
            "quadratics",
            3,
            "Evaluate x^2 - 4 when x = 3.",
            "5",
            &["2", "-1", "13"],
        ),
        numeric(
            "word",
            1,
            "Tickets cost 7 dollars each. How many can you buy with 50 dollars?",
            "7",
            &["8", "6", "350"],
        ),
        numeric(
            "word",
            2,
            "Twice a number plus 3 is 17. What is the number?",
            "7",
            &["10", "14", "8.5"],
        ),
        mcq(
            "word",
            3,
            "In a word problem, \"is\" usually means what?",
            &["plus", "minus", "equals", "times"],
            2,
        ),
    ];
    Curriculum {
        material: NewMaterial {
            id: "algebra-1".into(),
            title: "Algebra 1".into(),
            source: "built-in simulation curriculum".into(),
        },
        concepts,
        questions,
    }
}

// The student ---------------------------------------------------------------------------------

const DAY: i64 = 86_400;
const LEARN: f64 = 0.25;
const SPACED_GROWTH: f64 = 1.9;
const CRAMMED_GROWTH: f64 = 1.02;
const MAX_STABILITY_DAYS: f64 = 90.0;
const SKIP_DAY: f64 = 0.45;
const FOLLOW_FIRST: f64 = 0.65;

#[derive(Debug, Clone)]
struct Memory {
    skill: f64,
    stability: f64,
    last: Option<i64>,
}

struct Student {
    rng: Rng,
    memory: BTreeMap<String, Memory>,
    asked: BTreeMap<String, u32>,
    last_question: BTreeMap<String, String>,
    answers: u32,
    changes: u32,
    log: Vec<String>,
}

impl Student {
    fn memory(&mut self, concept: &str) -> &mut Memory {
        if !self.memory.contains_key(concept) {
            let skill = 0.10 + 0.15 * self.rng.unit();
            self.memory.insert(
                concept.to_string(),
                Memory {
                    skill,
                    stability: 1.5,
                    last: None,
                },
            );
        }
        self.memory.get_mut(concept).expect("just inserted")
    }

    /// The chance of a right answer to a question of `kind` on `concept` at `now` (epoch secs).
    fn p_correct(&mut self, concept: &str, kind: grade::Kind, now: i64) -> f64 {
        let m = self.memory(concept).clone();
        let retention = m.last.map_or(1.0, |t| {
            (-((now - t) as f64 / DAY as f64) / m.stability).exp()
        });
        let guess = if kind == grade::Kind::Mcq { 0.25 } else { 0.02 };
        guess + (0.96 - guess) * m.skill * retention
    }

    /// The student learns from every Keystone-graded answer, right or wrong (the key is shown).
    fn learn(&mut self, concept: &str, now: i64) {
        let m = self.memory(concept);
        let gap_days = m.last.map_or(0.0, |t| (now - t) as f64 / DAY as f64);
        m.stability = (m.stability
            * if gap_days >= 0.5 {
                SPACED_GROWTH
            } else {
                CRAMMED_GROWTH
            })
        .min(MAX_STABILITY_DAYS);
        m.skill += LEARN * (1.0 - m.skill);
        m.last = Some(now);
    }

    fn answer_id(&mut self) -> String {
        self.answers += 1;
        format!("a{:05}", self.answers)
    }

    fn change_id(&mut self) -> String {
        self.changes += 1;
        format!("m{:05}", self.changes)
    }
}

fn at(epoch: i64) -> String {
    Timestamp::from_second(epoch)
        .expect("simulated time is in range")
        .to_string()
}

/// What a run did, beyond what the store can tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimReport {
    pub config: SimConfig,
    /// Days on which the student studied.
    pub sessions: u32,
    /// The time of the final review check.
    pub ended_at: String,
    /// One line per visit: when, which concept `next_to_study` led to, its rung and its
    /// explanation. The explanation depends on the time passed to `next_to_study`, so this log
    /// (which the store does not keep) shows a wall-clock leak the dump alone would not.
    pub log: Vec<String>,
}

/// Replays the seeded history into a **fresh** store (the curriculum is created first), then runs
/// a final review check at the end of the last day. Fails if the store already holds the
/// curriculum.
pub fn run(conn: &mut Connection, cfg: &SimConfig) -> Result<SimReport> {
    if cfg.days == 0 || cfg.days > MAX_DAYS {
        return Err(Error::BadValue {
            field: "days",
            value: format!("{} (must be 1 to {MAX_DAYS})", cfg.days),
        });
    }
    let start: Timestamp = START.parse().expect("START is valid");
    let start = start.as_second();
    let cur = curriculum();
    let created = at(start);
    graph::add_concepts(
        conn,
        std::slice::from_ref(&cur.material),
        &cur.concepts,
        &created,
    )?;
    for q in &cur.questions {
        grade::create_question(conn, &q.question, &created)?;
    }
    let mut by_concept: BTreeMap<&str, Vec<&SimQuestion>> = BTreeMap::new();
    for q in &cur.questions {
        by_concept
            .entry(q.question.concept_id.as_str())
            .or_default()
            .push(q);
    }

    let mut st = Student {
        rng: Rng::new(cfg.seed),
        memory: BTreeMap::new(),
        asked: BTreeMap::new(),
        last_question: BTreeMap::new(),
        answers: 0,
        changes: 0,
        log: Vec::new(),
    };
    let holiday_start = 14 + st.rng.below(7) as i64;
    let holiday_end = holiday_start + 5 + st.rng.below(5) as i64;
    let mut sessions = 0;
    for day in 0..i64::from(cfg.days) {
        let skipped = st.rng.chance(SKIP_DAY);
        let begin = start + day * DAY + (8 + st.rng.below(12) as i64) * 3600;
        if skipped || (holiday_start..holiday_end).contains(&day) {
            continue;
        }
        session(conn, &mut st, &by_concept, begin)?;
        sessions += 1;
    }
    // The final check: whatever has gone unreviewed past its interval becomes due.
    let end = start + i64::from(cfg.days) * DAY + 12 * 3600;
    mastery::apply_due_reviews(conn, &at(end), |_| st.change_id())?;
    Ok(SimReport {
        config: cfg.clone(),
        sessions,
        ended_at: at(end),
        log: st.log,
    })
}

/// One day's study: overdue concepts become due, then several visits to `next_to_study` picks.
fn session(
    conn: &mut Connection,
    st: &mut Student,
    by_concept: &BTreeMap<&str, Vec<&SimQuestion>>,
    begin: i64,
) -> Result<()> {
    let mut now = begin;
    mastery::apply_due_reviews(conn, &at(now), |_| st.change_id())?;
    let visits = 3 + st.rng.below(3);
    for _ in 0..visits {
        let items = study::next_to_study(conn, &at(now), 3)?;
        if items.is_empty() {
            break;
        }
        let pick = if items.len() == 1 || st.rng.chance(FOLLOW_FIRST) {
            0
        } else {
            1 + st.rng.below(items.len() - 1)
        };
        let id = items[pick].id.clone();
        st.log.push(format!(
            "{} visit {} ({}): {}",
            at(now),
            id,
            items[pick].status.as_str(),
            items[pick].explanation
        ));
        let qs = &by_concept[id.as_str()];
        let graded: Vec<&SimQuestion> = qs
            .iter()
            .copied()
            .filter(|q| q.question.key.kind() != grade::Kind::FreeText)
            .collect();
        for _ in 0..2 + st.rng.below(2) {
            let q = choose(st, &id, &graded);
            now += 60 + st.rng.below(240) as i64;
            answer(conn, st, q, now)?;
        }
        if st.rng.chance(0.15)
            && let Some(q) = qs
                .iter()
                .find(|q| q.question.key.kind() == grade::Kind::FreeText)
        {
            now += 120 + st.rng.below(300) as i64;
            write_free_text(conn, st, q, now)?;
        }
        now += 120;
    }
    Ok(())
}

/// The least-asked question of the concept, not the one just asked if there is a choice.
fn choose<'a>(st: &mut Student, concept: &str, graded: &[&'a SimQuestion]) -> &'a SimQuestion {
    let last = st.last_question.get(concept).cloned();
    let fewest = graded
        .iter()
        .filter(|q| Some(&q.question.id) != last.as_ref())
        .map(|q| st.asked.get(&q.question.id).copied().unwrap_or(0))
        .min()
        .unwrap_or(0);
    let pool: Vec<&SimQuestion> = graded
        .iter()
        .copied()
        .filter(|q| Some(&q.question.id) != last.as_ref())
        .filter(|q| st.asked.get(&q.question.id).copied().unwrap_or(0) == fewest)
        .collect();
    let q = pool[st.rng.below(pool.len())];
    *st.asked.entry(q.question.id.clone()).or_default() += 1;
    st.last_question
        .insert(concept.to_string(), q.question.id.clone());
    q
}

fn answer(conn: &mut Connection, st: &mut Student, q: &SimQuestion, now: i64) -> Result<()> {
    let concept = q.question.concept_id.as_str();
    let kind = q.question.key.kind();
    let p = st.p_correct(concept, kind, now);
    let right = st.rng.chance(p);
    let mut verbatim = if right || q.wrong.is_empty() {
        q.right.clone()
    } else {
        q.wrong[st.rng.below(q.wrong.len())].clone()
    };
    // A student types "NUMERATOR" or " numerator " as readily as "numerator".
    if kind == grade::Kind::ShortExact && st.rng.chance(0.25) {
        verbatim = format!(" {} ", verbatim.to_uppercase());
    }
    let (aid, cid) = (st.answer_id(), st.change_id());
    mastery::submit_and_evaluate(conn, &q.question.id, &aid, &verbatim, &at(now), &cid)?;
    st.learn(concept, now);
    Ok(())
}

fn write_free_text(
    conn: &mut Connection,
    st: &mut Student,
    q: &SimQuestion,
    now: i64,
) -> Result<()> {
    let (aid, cid) = (st.answer_id(), st.change_id());
    mastery::submit_and_evaluate(conn, &q.question.id, &aid, &q.right, &at(now), &cid)?;
    let ok = st.rng.chance(0.7);
    grade::grade_free_text(conn, &aid, ok, &at(now + 30))
}

/// Creates a new store file at `path` and simulates into it. Refuses to overwrite anything that
/// exists there ([`Error::OutputExists`]) and does not create a missing parent directory
/// ([`Error::OutputDirMissing`]).
///
/// The store is built in a temporary file next to `path` and linked into place only when the run
/// succeeded (the link fails if `path` appeared meanwhile, so two runs cannot both win). A failed
/// run leaves nothing behind, so it can be retried.
pub fn create(path: &Path, cfg: &SimConfig) -> Result<(SimReport, Summary)> {
    create_with(path, cfg, |_| Ok(()))
}

/// [`create`], with `after` run on the finished store before it is put in place; an error from it
/// abandons the run (used to test that a failure leaves nothing behind).
pub fn create_with(
    path: &Path,
    cfg: &SimConfig,
    after: impl FnOnce(&mut Connection) -> Result<()>,
) -> Result<(SimReport, Summary)> {
    check_config(cfg)?;
    let exists = || Error::OutputExists(path.display().to_string());
    if path.symlink_metadata().is_ok() {
        return Err(exists());
    }
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    if !dir.is_dir() {
        return Err(Error::OutputDirMissing(dir.display().to_string()));
    }
    let name = path
        .file_name()
        .ok_or_else(|| Error::OutputExists(path.display().to_string()))?
        .to_string_lossy();
    let temp = dir.join(format!(".{name}.{}.partial.rl", std::process::id()));
    let lock = dir.join(format!(".{name}.{}.partial.rl.lock", std::process::id()));
    let cleanup = || {
        let _ = std::fs::remove_file(&temp);
        let _ = std::fs::remove_file(&lock);
    };
    cleanup();
    let built = build(&temp, cfg, after);
    let (report, summary) = match built {
        Ok(v) => v,
        Err(e) => {
            cleanup();
            return Err(e);
        }
    };
    let placed = match std::fs::hard_link(&temp, path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(exists()),
        // No hard links here (some filesystems): fall back to a rename after another check.
        Err(_) if path.symlink_metadata().is_err() => {
            std::fs::rename(&temp, path).map_err(|source| Error::Io {
                path: path.display().to_string(),
                source,
            })
        }
        Err(_) => Err(exists()),
    };
    cleanup();
    placed?;
    Ok((report, summary))
}

fn build(
    temp: &Path,
    cfg: &SimConfig,
    after: impl FnOnce(&mut Connection) -> Result<()>,
) -> Result<(SimReport, Summary)> {
    let config = StoreConfig {
        timezone: cfg.timezone.clone(),
        ..StoreConfig::default()
    };
    let (db, _) = schema::open(temp, &config)?;
    let mut conn = db.connect()?;
    let report = run(&mut conn, cfg)?;
    let summary = summarize(&mut conn)?;
    after(&mut conn)?;
    drop(conn);
    db.checkpoint_if_pending()?;
    Ok((report, summary))
}

/// Parses the arguments of `keystone simulate` (after the subcommand name) into the config and
/// the output path. Every error names the flag; a repeated flag is refused.
pub fn parse_args(args: &[String]) -> std::result::Result<(SimConfig, std::path::PathBuf), String> {
    let mut cfg = SimConfig::default();
    let mut out: Option<String> = None;
    let mut seen: Vec<&str> = Vec::new();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let flag = flag.as_str();
        if !["--seed", "--days", "--timezone", "--out"].contains(&flag) {
            return Err(format!("unknown argument `{flag}`"));
        }
        if seen.contains(&flag) {
            return Err(format!("{flag} given more than once"));
        }
        seen.push(flag);
        let v = it.next().ok_or(format!("{flag} needs a value"))?;
        let num = |what: &str| format!("{flag}: invalid {what} '{v}'");
        match flag {
            "--seed" => cfg.seed = v.parse().map_err(|_| num("number"))?,
            "--days" => cfg.days = v.parse().map_err(|_| num("number"))?,
            "--timezone" => cfg.timezone = v.clone(),
            _ => out = Some(v.clone()),
        }
    }
    let out = out.ok_or("--out PATH is required")?;
    Ok((cfg, out.into()))
}

// Summary -------------------------------------------------------------------------------------

/// What a store holds, read back through the public queries. Stable for a given store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    /// Concepts per rung now, in [`RUNGS`] order.
    pub rungs_now: Vec<(Status, usize)>,
    /// The rungs any concept has ever stood on (`not_started` counts for every concept), in
    /// [`RUNGS`] order.
    pub rungs_reached: Vec<Status>,
    /// Transitions into `slipped`.
    pub slips: usize,
    /// Transitions `mastered` to `due`.
    pub due_reviews: usize,
    /// Transitions `due` to `mastered`: reviews passed.
    pub reviews_passed: usize,
    /// Keystone-graded answers: total, right.
    pub graded_answers: usize,
    pub graded_right: usize,
    /// Free-text answers (model-graded, never evidence).
    pub free_text_answers: usize,
    pub at_risk: usize,
    pub load_bearing: usize,
}

impl Summary {
    /// How many concepts are on `rung` now.
    pub fn now(&self, rung: Status) -> usize {
        self.rungs_now
            .iter()
            .find(|(r, _)| *r == rung)
            .map_or(0, |(_, n)| *n)
    }

    /// Whether every rung is occupied now.
    pub fn every_rung_now(&self) -> bool {
        self.rungs_now.iter().all(|(_, n)| *n > 0)
    }
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let counts: Vec<String> = self
            .rungs_now
            .iter()
            .map(|(r, n)| format!("{} {n}", r.as_str()))
            .collect();
        let reached: Vec<&str> = self.rungs_reached.iter().map(Status::as_str).collect();
        writeln!(f, "rungs now:      {}", counts.join(", "))?;
        writeln!(f, "rungs reached:  {}", reached.join(", "))?;
        writeln!(f, "slips:          {}", self.slips)?;
        writeln!(
            f,
            "due reviews:    {} ({} passed)",
            self.due_reviews, self.reviews_passed
        )?;
        writeln!(
            f,
            "answers:        {} graded ({} right, {} wrong), {} free text",
            self.graded_answers,
            self.graded_right,
            self.graded_answers - self.graded_right,
            self.free_text_answers
        )?;
        write!(
            f,
            "warnings:       {} at risk, {} load-bearing",
            self.at_risk, self.load_bearing
        )
    }
}

fn text(r: &QueryResult, row: usize, name: &'static str) -> Result<String> {
    let i = r
        .header
        .columns
        .iter()
        .position(|c| c == name)
        .ok_or(Error::BadValue {
            field: name,
            value: "missing".into(),
        })?;
    Ok(r.rows[row][i].to_display_string())
}

/// Reads the summary of any Keystone store (not only a simulated one).
pub fn summarize(conn: &mut Connection) -> Result<Summary> {
    let concepts = queries::LIST_CONCEPTS.run(conn, Default::default())?;
    let mut now: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut ids = Vec::new();
    for row in 0..concepts.rows.len() {
        let status = Status::parse(&text(&concepts, row, "status")?)?;
        *now.entry(status.as_str()).or_default() += 1;
        ids.push(text(&concepts, row, "id")?);
    }
    let mut reached: Vec<&'static str> = Vec::new();
    if !ids.is_empty() {
        reached.push(Status::NotStarted.as_str());
    }
    let (mut slips, mut due_reviews, mut reviews_passed) = (0, 0, 0);
    for id in &ids {
        let h = queries::CONCEPT_HISTORY.run(conn, params([("id", s(id))]))?;
        for row in 0..h.rows.len() {
            let (from, to) = (text(&h, row, "from")?, text(&h, row, "to")?);
            let to = Status::parse(&to)?;
            reached.push(to.as_str());
            match (from.as_str(), to) {
                (_, Status::Slipped) => slips += 1,
                ("mastered", Status::Due) => due_reviews += 1,
                ("due", Status::Mastered) => reviews_passed += 1,
                _ => {}
            }
        }
    }
    let answers = queries::LIST_ANSWERS.run(conn, Default::default())?;
    let (mut graded_answers, mut graded_right, mut free_text_answers) = (0, 0, 0);
    for row in 0..answers.rows.len() {
        if text(&answers, row, "grader")? == "keystone" {
            graded_answers += 1;
            graded_right += usize::from(text(&answers, row, "correct")? == "true");
        } else {
            free_text_answers += 1;
        }
    }
    Ok(Summary {
        rungs_now: RUNGS
            .iter()
            .map(|r| (*r, now.get(r.as_str()).copied().unwrap_or(0)))
            .collect(),
        rungs_reached: RUNGS
            .iter()
            .copied()
            .filter(|r| reached.contains(&r.as_str()))
            .collect(),
        slips,
        due_reviews,
        reviews_passed,
        graded_answers,
        graded_right,
        free_text_answers,
        at_risk: study::at_risk(conn)?.len(),
        load_bearing: study::load_bearing_warnings(conn)?.len(),
    })
}

// Canonical dump ------------------------------------------------------------------------------

fn dump_result(out: &mut String, label: &str, r: &QueryResult) {
    for row in &r.rows {
        let fields: Vec<String> = r
            .header
            .columns
            .iter()
            .zip(row)
            .map(|(c, v)| format!("{c}={v:?}"))
            .collect();
        let _ = writeln!(out, "{label} {}", fields.join(" "));
    }
}

/// The store's contents as sorted text, built from the named read queries (so it shows what the
/// public APIs show): the Meta fields, each concept with all its properties, its status history
/// and the evidence of each change, the prerequisite edges, every question (never its key), and
/// every answer. Not in it: materials and `FROM_MATERIAL` links, answer keys, the graph clock, and
/// the `created_at` fields (`Meta.created_at` is the wall-clock time the file was created); no
/// named query reads them. Two runs with the same seed, days and timezone on the same platform
/// give identical text (the student's `f64::exp` may differ by an ulp between math libraries).
pub fn canonical_dump(conn: &mut Connection) -> Result<String> {
    let mut out = String::new();
    dump_result(
        &mut out,
        "meta",
        &queries::META_READ.run(conn, Default::default())?,
    );
    let concepts = queries::LIST_CONCEPTS.run(conn, Default::default())?;
    let mut ids: Vec<String> = (0..concepts.rows.len())
        .map(|row| text(&concepts, row, "id"))
        .collect::<Result<_>>()?;
    ids.sort();
    for id in &ids {
        let p = || params([("id", s(id))]);
        dump_result(&mut out, "concept", &queries::READ_CONCEPT.run(conn, p())?);
        dump_result(
            &mut out,
            "change",
            &queries::CONCEPT_HISTORY.run(conn, p())?,
        );
    }
    dump_result(
        &mut out,
        "requires",
        &queries::LIST_REQUIRES.run(conn, Default::default())?,
    );
    dump_result(
        &mut out,
        "question",
        &queries::LIST_QUESTIONS.run(conn, Default::default())?,
    );
    dump_result(
        &mut out,
        "answer",
        &queries::LIST_ANSWERS.run(conn, Default::default())?,
    );
    Ok(out)
}

/// Checks `days` and `timezone` the way the CLI does, before anything is created.
pub fn check_config(cfg: &SimConfig) -> Result<()> {
    time::check_timezone(&cfg.timezone)?;
    if cfg.days == 0 || cfg.days > MAX_DAYS {
        return Err(Error::BadValue {
            field: "days",
            value: format!("{} (must be 1 to {MAX_DAYS})", cfg.days),
        });
    }
    Ok(())
}
