/**
 * Mirror of src/mcp/guide.rs — keep in sync.
 *
 * The student guide text the MCP server hands assistants (the `help` tool and the
 * `getting_started` block) is written once in Rust; this file mirrors it for /help, so the
 * page and the chat say the same thing in the same words. The strings below are copied word
 * for word, and guide.test.ts pins them verbatim against the Rust constants (generated
 * from src/mcp/guide.rs itself). If the Rust text changes, change this file and re-pin.
 */

export const ASSISTANT_CTA = "Open your assistant and say Keystone review";

export const WHAT =
  "Keystone is your study record: it keeps your topics and answers in one place and asks you questions in the chat you already use; when its dashboard is running, your progress is also on a web page in your browser.";

export const START_WAYS = [
  "Paste material you are studying — notes, a chapter or a syllabus — and ask your assistant to turn it into topics and questions.",
  "Name a topic, such as fractions or the causes of the First World War, and ask your assistant to build that topic and its questions.",
  "Describe a course you are taking and ask your assistant to outline its topics in the order they build on each other."
] as const;

export const EXAMPLES = [
  "“Use Keystone: turn these notes into topics and questions, then ask me the first one.”",
  "“Keystone review: what should I answer today?”",
  "“What am I stuck on? I’m confused about ratios.”"
] as const;

export const DAILY_RHYTHM =
  "A little each day works best: mastering a topic takes correct answers that count on at least 3 different days, spread over time, so coming back tomorrow is part of the plan, not falling behind.";

export const REVIEW =
  "A mastered topic comes back for a quick check after its review interval passes — 3 days when it is first mastered. Answer the check correctly and a mastered topic stays mastered; a topic due for a check goes back to mastered when its mastery gates are still met, and answering correctly before the interval passes pushes the next check further away. If your latest answer on it is wrong, it needs practice again.";

/** The daily section, assembled exactly as the Rust `daily_text` assembles it. */
export const DAILY = `${DAILY_RHYTHM} Each day, ask your assistant for today's review: it checks what is due for a quick check and what is ready to answer next, then asks you one question at a time. ${REVIEW} ${ASSISTANT_CTA} — that is all you need to say to start a review in your assistant.`;

export const MASTERY =
  "Topics move from not started to started to practising to mastered as you answer questions correctly. Only answers Keystone grades itself — multiple-choice, number and short-answer questions — count toward mastery. Open answers written in your own words are read and graded by your assistant and saved in your record, but they never count toward mastery. To master a topic you need all of these: a score of at least 8; correct answers that count to at least 2 different questions; correct answers on at least 3 different days; and those correct answers spread over time, with the first and last at least 14 days apart or spanning at least 30% of the time since your first answer in that subject. Your score gives a point for each new day with a correct answer and 2 for each new question, and takes 3 off each time a mastered topic needs practice again. Your first correct answer starts a topic; a second correct answer moves it to practising. After a topic needs practice again, wait 2 days before correct answers can master it again. If your latest answer on a mastered topic, or on a topic due for a quick check, is wrong, that topic needs practice again: topics built on it are worth rechecking, and a topic you have not started that needs it first is Not ready yet until it is mastered again. On your dashboard your topics are grouped as Practising, Ready to start, Not ready yet and Mastered.";

export const DASHBOARD =
  "When the dashboard is running, it is a web page in your browser showing today’s topics, your progress group by group, and what each topic still needs. Your assistant shows you its link as a clickable link when it mentions your progress; use the link in a tool result rather than typing an address yourself.";

export const MISTAKES =
  "If a topic was added by mistake, you can retire it: ask your assistant to retire the topic, and it stops appearing in your study lists and progress and no longer holds back topics built on it. Its questions and answers stay in your record, and you can bring the topic back any time if it turns out to be needed. If it is a duplicate of another topic, ask your assistant to merge it into the right one instead: the right topic keeps its progress, and the questions and answers move across to it.";

export interface GuideSection {
  id: string;
  title: string;
  /** The section's paragraph text, for display. */
  text: string;
}

/** The /help sections, in the Rust guide's topic order. */
export const GUIDE_SECTIONS: GuideSection[] = [
  { id: "daily", title: "Your daily rhythm", text: DAILY },
  { id: "mastery", title: "How mastery works", text: MASTERY },
  { id: "dashboard", title: "Your dashboard", text: DASHBOARD },
  { id: "mistakes", title: "Mistakes and duplicates", text: MISTAKES }
];
