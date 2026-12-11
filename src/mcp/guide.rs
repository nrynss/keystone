//! The student guide: the one written explanation of how Keystone works, shared by every
//! student-facing surface so they cannot drift apart.
//!
//! Surfaces built from this module: the `getting_started` block on an empty record
//! ([`getting_started_json`]), the `help` tool ([`help_json`]), the MCP prompts
//! ([`prompt_text`]) and the shared sentences inside `INSTRUCTIONS` in [`super`]. A future
//! `/help` web page (#46) should reuse these constants rather than copy the words. A drift
//! test (`tests/it/mcp.rs`) pins the shared sentences across the surfaces.
//!
//! Every factual claim here is checked against the code it describes; the source of each is
//! listed in `docs/mcp.md` ("Getting started, help and prompts"). In short: mastery gates in
//! `src/mastery.rs` (score 8, at least 2 questions, at least 3 days, the spread rule, the
//! 48-hour wait after needing practice again), review intervals in `docs/graph-model.md`,
//! what counts toward mastery in `src/grade.rs` / `src/mastery.rs`, and merging in
//! `src/graph.rs`. Student-facing words follow the dashboard glossary in
//! `web/src/lib/format.ts` (#58): topics, Practising / Ready to start / Not ready yet /
//! Mastered, "needs practice again", and answers that count toward mastery.
//!
//! Retiring topics landed in #53; only [`MISTAKES`] changed for it.

use serde_json::{Value as Json, json};

use super::error::ToolError;

/// The shared call to action, word for word. This exact string is also the dashboard's
/// `ASSISTANT_CTA` in `web/src/lib/format.ts` (line 12 there); the two cannot be
/// compile-checked across Rust and TypeScript, so a test here pins the exact wording and
/// `docs/dashboard.md` names the sharing.
pub const ASSISTANT_CTA: &str = "Open your assistant and say Keystone review";

/// What Keystone is, in one sentence.
pub const WHAT: &str = "Keystone is your study record: it keeps your topics and answers in \
one place and asks you questions in the chat you already use; when its dashboard is \
running, your progress is also on a web page in your browser.";

/// Three ways to start.
pub const START_WAYS: [&str; 3] = [
    "Paste material you are studying \u{2014} notes, a chapter or a syllabus \u{2014} and ask \
     your assistant to turn it into topics and questions.",
    "Name a topic, such as fractions or the causes of the First World War, and ask your \
     assistant to build that topic and its questions.",
    "Describe a course you are taking and ask your assistant to outline its topics in the \
     order they build on each other.",
];

/// Three example things to say.
pub const EXAMPLES: [&str; 3] = [
    "\u{201C}Use Keystone: turn these notes into topics and questions, then ask me the first \
     one.\u{201D}",
    "\u{201C}Keystone review: what should I answer today?\u{201D}",
    "\u{201C}What am I stuck on? I\u{2019}m confused about ratios.\u{201D}",
];

/// The daily rhythm, in one sentence. Guidance, not a Keystone limit: nothing stops a
/// student answering many questions in a day, but the distinct-days mastery gate (at least
/// 3 different days, `mastery::MIN_DISTINCT_DAYS`) is what makes coming back tomorrow part
/// of mastering a topic. This sentence also appears verbatim in `INSTRUCTIONS`; a drift
/// test pins that.
pub const DAILY_RHYTHM: &str = "A little each day works best: mastering a topic takes \
correct answers that count on at least 3 different days, spread over time, so coming back \
tomorrow is part of the plan, not falling behind.";

/// How a mastered topic comes back for a check (`mastery::INITIAL_REVIEW_INTERVAL_DAYS` is
/// 3; an on-time correct answer while mastered doubles the interval, a late one keeps it,
/// and needing practice again resets it to 3). A topic due for a check returns to mastered
/// on a correct answer only while its mastery gates are still met, and a wrong latest
/// answer slips a mastered or due topic (an older backdated one does not).
pub const REVIEW: &str = "A mastered topic comes back for a quick check after its review \
interval passes \u{2014} 3 days when it is first mastered. Answer the check correctly and \
a mastered topic stays mastered; a topic due for a check goes back to mastered when its \
mastery gates are still met, and answering correctly before the interval passes pushes \
the next check further away. If your latest answer on it is wrong, it needs practice \
again.";

/// How mastery is earned: the gates (`mastery::MASTERED_SCORE` 8,
/// `MIN_DISTINCT_QUESTIONS` 2, `MIN_DISTINCT_DAYS` 3, and the spread
/// rule: correct answers spanning at least 14 days, or at least 30% of the time since the
/// first answer in the topic's subject), the score (`distinct_days + 2 * distinct_questions -
/// 3 * slips`), what counts, the seen-to-practising threshold (`PRACTISING_SCORE` 3,
/// applied on a correct answer once a topic is already started: the first correct answer
/// moves a topic only to started, whatever its score), and the 48-hour wait after needing
/// practice again (`mastery::COOLDOWN_HOURS`).
pub const MASTERY: &str = "Topics move from not started to started to practising to \
mastered as you answer questions correctly. Only answers Keystone grades itself \
\u{2014} multiple-choice, number and short-answer questions \u{2014} count toward mastery. \
Open answers written in your own words are read and \
graded by your assistant and saved in your record, but they never count toward mastery. \
To master a topic you need all of these: a score of at least 8; correct answers that \
count to at least 2 different questions; correct answers on at least 3 different days; \
and those correct answers spread over time, with the first and last at least 14 days \
apart or spanning at least 30% of the time since your first answer in that subject. Your score gives a \
point for each new day with a correct answer and 2 for each new question, and takes 3 \
off each time a mastered topic needs practice again. Your first correct answer starts a \
topic; a second correct answer moves it to practising. After a topic needs practice \
again, wait 2 days before correct answers can master it \
again. If your latest answer on a mastered topic, or on a topic due for a quick check, is \
wrong, that topic needs practice again: topics built on it are worth rechecking, and a \
topic you have not started that needs it first is Not ready yet until it is mastered \
again. On your dashboard your topics are grouped as \
Practising, Ready to start, Not ready yet and Mastered.";

/// The dashboard, and how its link reaches the student. The clickable-link rule is the
/// server `INSTRUCTIONS` clause from #57, in student words.
pub const DASHBOARD: &str = "When the dashboard is running, it is a web page in your \
browser showing today\u{2019}s topics, your progress group by group, and what each topic \
still needs. Your assistant shows you its link as a clickable link when it mentions your \
progress; use the link in a tool result rather than typing an address yourself.";

/// Mistakes. A topic added by mistake can be retired (#53): it leaves the study lists and
/// progress and stops holding back topics built on it, its questions and answers stay in the
/// record, and it can be brought back. A duplicate is merged instead:
/// `graph::merge_concepts` consolidates a topic into another, keeping the surviving topic's
/// progress and moving its questions, history, materials and edges across.
pub const MISTAKES: &str = "If a topic was added by mistake, you can retire it: ask your \
assistant to retire the topic, and it stops appearing in your study lists and progress and no \
longer holds back topics built on it. Its questions and answers stay in your record, and you \
can bring the topic back any time if it turns out to be needed. If it is a duplicate of \
another topic, ask your assistant to merge it into the right one instead: the right topic \
keeps its progress, and the questions and answers move across to it.";

/// The `help` topics, in order.
pub const TOPICS: [&str; 5] = ["start", "daily", "mastery", "dashboard", "mistakes"];

/// One prompt offered to clients that present prompts (`prompts/list`): a stable id, the
/// human title a menu shows, and a one-line description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptDef {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
}

/// The four prompts. No arguments, so every client handles them the same way.
pub const PROMPTS: [PromptDef; 4] = [
    PromptDef {
        name: "start_studying",
        title: "Start studying a topic",
        description: "Explain how Keystone works, set up topics and questions, and ask the \
                      first one.",
    },
    PromptDef {
        name: "todays_review",
        title: "Today's review",
        description: "Answer today's due checks and ready topics, one question at a time.",
    },
    PromptDef {
        name: "what_am_i_stuck_on",
        title: "What am I stuck on?",
        description: "Find the topics behind what confuses you and what to practise first.",
    },
    PromptDef {
        name: "show_my_progress",
        title: "Show my progress",
        description: "Summarise your topics, what is due, and what to do first.",
    },
];

/// The prompt called `name`, if there is one.
pub fn prompt_def(name: &str) -> Option<&'static PromptDef> {
    PROMPTS.iter().find(|p| p.name == name)
}

/// Every prompt name, joined for an error message.
pub fn prompt_names() -> String {
    PROMPTS
        .iter()
        .map(|p| p.name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The text a prompt expands to: one short instruction for the assistant, built from the
/// constants above so the surfaces cannot drift. `None` for an unknown name.
pub fn prompt_text(name: &str) -> Option<String> {
    let text = match name {
        "start_studying" => format!(
            "Use Keystone to start studying with me. Call help with topic \"start\" (or read \
             the getting_started block from next_to_study, progress or due_for_review) and \
             explain how Keystone works in plain words, including: {DAILY_RHYTHM} Then help \
             me choose a starting point \u{2014} material I paste, a topic I name, or a \
             course I describe \u{2014} add its topics and questions with add_material, \
             add_concepts and add_questions (pass the subject's name as subject to \
             add_concepts when it is a new subject), and ask me the first question with \
             get_question. Show my dashboard link as a clickable link whenever you mention \
             my progress."
        ),
        "todays_review" => format!(
            "Time for my daily Keystone review. {ASSISTANT_CTA}. Call due_for_review and \
             next_to_study, ask me one question at a time with get_question, and submit \
             each answer exactly as I give it with submit_answer. Show my dashboard link as \
             a clickable link when you mention my progress, and finish by telling me when \
             to come back and what that unlocks."
        ),
        "what_am_i_stuck_on" => "I am stuck on something. Call recall with my own words for \
             what confuses me, and explain in plain words which earlier topics may be \
             behind it and what to practise first. If I need to know what a topic still \
             needs, call why for it. Show my dashboard link as a clickable link when you \
             mention my progress."
            .to_string(),
        "show_my_progress" => "Use Keystone to show my progress in plain words. Call progress \
             and due_for_review, group my topics as Practising, Ready to start, Not ready \
             yet or Mastered, and say what is due for a check today and what to do first. \
             Show my dashboard link as a clickable link, starting with the first mention, \
             and never invent a dashboard URL."
            .to_string(),
        _ => return None,
    };
    Some(text)
}

/// The daily section: the rhythm sentence, what a day looks like, the review check, and the
/// shared words for starting one.
fn daily_text() -> String {
    format!(
        "{DAILY_RHYTHM} Each day, ask your assistant for today's review: it checks what is \
         due for a quick check and what is ready to answer next, then asks you one question \
         at a time. {REVIEW} {ASSISTANT_CTA} \u{2014} that is all you need to say to start \
         a review in your assistant."
    )
}

/// The block carried by `next_to_study`, `progress` and `due_for_review` when the student's
/// record has no topics yet. `dashboard_url` is the student's dashboard page, present only
/// when a dashboard is running and the student is known; it is then the same value as the
/// top-level `dashboard_url` the MCP layer adds to every result. Without a dashboard the
/// block is still there, just with no link in it.
pub fn getting_started_json(dashboard_url: Option<&str>) -> Json {
    let mut block = json!({
        "what": WHAT,
        "start_ways": START_WAYS,
        "examples": EXAMPLES,
        "daily": daily_text(),
        "dashboard": DASHBOARD,
    });
    if let Some(url) = dashboard_url {
        block["dashboard_url"] = json!(url);
    }
    block
}

/// The `help` tool's result: the full guide with no topic, or one section for a topic
/// (`start`, `daily`, `mastery`, `dashboard`, `mistakes`; matched trimmed and
/// case-insensitively). An unknown topic is refused, naming the topics there are.
pub fn help_json(topic: Option<&str>) -> Result<Json, ToolError> {
    let Some(topic) = topic else {
        return Ok(json!({
            "what": WHAT,
            "start_ways": START_WAYS,
            "examples": EXAMPLES,
            "daily": daily_text(),
            "mastery": MASTERY,
            "dashboard": DASHBOARD,
            "mistakes": MISTAKES,
            "topics": TOPICS,
        }));
    };
    let topic = topic.trim().to_ascii_lowercase();
    let shown = topic.clone();
    Ok(match topic.as_str() {
        "start" => json!({
            "topic": "start",
            "title": "Getting started",
            "what": WHAT,
            "start_ways": START_WAYS,
            "examples": EXAMPLES,
        }),
        "daily" => json!({
            "topic": "daily",
            "title": "Your daily rhythm",
            "daily_rhythm": DAILY_RHYTHM,
            "text": daily_text(),
        }),
        "mastery" => json!({
            "topic": "mastery",
            "title": "How mastery works",
            "text": MASTERY,
        }),
        "dashboard" => json!({
            "topic": "dashboard",
            "title": "Your dashboard",
            "text": DASHBOARD,
        }),
        "mistakes" => json!({
            "topic": "mistakes",
            "title": "Mistakes and duplicates",
            "text": MISTAKES,
        }),
        _ => {
            return Err(ToolError::invalid(format!(
                "unknown help topic `{shown}`: topics are {}",
                TOPICS.join(", ")
            )));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact shared call to action, pinned against `ASSISTANT_CTA` in
    /// `web/src/lib/format.ts` (its comment there says #56 must reuse the wording; this
    /// test is the Rust side of that pin, since the two cannot be compile-checked).
    #[test]
    fn the_shared_call_to_action_matches_the_web_wording_exactly() {
        assert_eq!(ASSISTANT_CTA, "Open your assistant and say Keystone review");
    }

    /// Student-facing words only (#58): no internal vocabulary in the guide, the prompts
    /// or the server instructions. Tool names themselves (underscored) are how an
    /// assistant calls things and are not labels, so the scan looks for the label forms.
    #[test]
    fn student_facing_text_avoids_internal_words() {
        let mut surfaces = vec![
            help_json(None).unwrap().to_string(),
            help_json(Some("start")).unwrap().to_string(),
            getting_started_json(Some("http://127.0.0.1:7878/students/ann")).to_string(),
            getting_started_json(None).to_string(),
            super::super::INSTRUCTIONS.to_string(),
        ];
        for p in &PROMPTS {
            surfaces.push(prompt_text(p.name).unwrap());
            surfaces.push(p.description.to_string());
            surfaces.push(p.title.to_string());
        }
        surfaces.push(MASTERY.to_string());
        for banned in [
            "locked",
            "sealed",
            "rests on",
            "slipped",
            "slipping",
            "evidence",
            "at-risk",
            "at risk",
            "grader",
            "load-bearing",
            "frontier",
            "dependents",
            "cooldown",
        ] {
            for s in &surfaces {
                assert!(
                    !s.to_lowercase().contains(banned),
                    "{banned:?} in student-facing text: {s}"
                );
            }
        }
    }

    #[test]
    fn help_topics_render_their_sections_and_refuse_unknown_ones() {
        for (topic, want) in [
            ("start", "Paste material you are studying"),
            ("daily", "A little each day works best"),
            ("mastery", "a score of at least 8"),
            ("mastery", "second correct answer moves it to practising"),
            ("dashboard", "web page in your browser"),
            ("mistakes", "merge it into the right one"),
        ] {
            let v = help_json(Some(topic)).unwrap();
            assert_eq!(v["topic"], topic);
            assert!(v.to_string().contains(want), "{topic}: {v}");
        }
        // Trimmed and case-insensitive.
        assert_eq!(help_json(Some(" Daily ")).unwrap()["topic"], "daily");
        // A single topic does not carry the other sections.
        let start = help_json(Some("start")).unwrap();
        assert!(!start.to_string().contains("cannot delete a topic"));
        // Unknown: refused, naming the topics there are.
        let e = help_json(Some("nope")).unwrap_err();
        assert_eq!(e.code, "invalid_input");
        for t in TOPICS {
            assert!(e.message.contains(t), "{e}");
        }
        // The full guide carries every section.
        let full = help_json(None).unwrap();
        for key in [
            "what",
            "start_ways",
            "examples",
            "daily",
            "mastery",
            "dashboard",
            "mistakes",
            "topics",
        ] {
            assert!(full.get(key).is_some(), "missing {key}: {full}");
        }
        assert_eq!(full["start_ways"].as_array().unwrap().len(), 3);
        assert_eq!(full["examples"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn getting_started_carries_a_dashboard_url_only_when_one_is_given() {
        let with = getting_started_json(Some("http://127.0.0.1:7878/students/ann"));
        assert_eq!(with["dashboard_url"], "http://127.0.0.1:7878/students/ann");
        assert_eq!(with["what"], WHAT);
        assert!(with["daily"].as_str().unwrap().contains(DAILY_RHYTHM));
        // No dashboard running: the guidance is still there, the dead link is not.
        let without = getting_started_json(None);
        assert_eq!(without.get("dashboard_url"), None);
        assert_eq!(without["what"], WHAT);
    }

    #[test]
    fn prompts_expand_from_the_shared_text() {
        assert_eq!(PROMPTS.len(), 4);
        let start = prompt_text("start_studying").unwrap();
        assert!(start.contains(DAILY_RHYTHM), "{start}");
        for tool in [
            "add_material",
            "add_concepts",
            "add_questions",
            "get_question",
        ] {
            assert!(start.contains(tool), "{tool} in {start}");
        }
        let today = prompt_text("todays_review").unwrap();
        assert!(today.contains(ASSISTANT_CTA), "{today}");
        for tool in ["due_for_review", "next_to_study", "submit_answer"] {
            assert!(today.contains(tool), "{tool} in {today}");
        }
        let stuck = prompt_text("what_am_i_stuck_on").unwrap();
        assert!(stuck.contains("recall") && stuck.contains("why"), "{stuck}");
        let progress = prompt_text("show_my_progress").unwrap();
        for want in ["progress", "due_for_review", "Practising", "Not ready yet"] {
            assert!(progress.contains(want), "{want} in {progress}");
        }
        assert_eq!(prompt_text("nope"), None);
        assert_eq!(prompt_def("todays_review").unwrap().title, "Today's review");
    }
}
