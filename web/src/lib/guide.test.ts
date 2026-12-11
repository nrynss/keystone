import { describe, expect, it } from "vitest";
import {
  ASSISTANT_CTA,
  DAILY,
  DAILY_RHYTHM,
  DASHBOARD,
  EXAMPLES,
  GUIDE_SECTIONS,
  MASTERY,
  MISTAKES,
  REVIEW,
  START_WAYS,
  WHAT
} from "./guide";

/**
 * Pins the mirrored guide text (src/mcp/guide.rs — see guide.ts) character for character.
 * The expected strings below were generated from the Rust constants themselves
 * (help_json / guide::*), so any wording change on either side fails here until both are
 * updated together: edit src/mcp/guide.rs, copy the new text into guide.ts, and re-pin.
 */
describe("guide mirror of src/mcp/guide.rs", () => {
  it("pins the shared call to action exactly (also web format.ts ASSISTANT_CTA)", () => {
    expect(ASSISTANT_CTA).toBe("Open your assistant and say Keystone review");
  });

  it("pins WHAT exactly", () => {
    expect(WHAT).toBe("Keystone is your study record: it keeps your topics and answers in one place and asks you questions in the chat you already use; when its dashboard is running, your progress is also on a web page in your browser.");
  });

  it("pins the daily-rhythm sentence and the assembled daily text exactly", () => {
    expect(DAILY_RHYTHM).toBe("A little each day works best: mastering a topic takes correct answers that count on at least 3 different days, spread over time, so coming back tomorrow is part of the plan, not falling behind.");
    expect(DAILY).toBe("A little each day works best: mastering a topic takes correct answers that count on at least 3 different days, spread over time, so coming back tomorrow is part of the plan, not falling behind. Each day, ask your assistant for today's review: it checks what is due for a quick check and what is ready to answer next, then asks you one question at a time. A mastered topic comes back for a quick check after its review interval passes — 3 days when it is first mastered. Answer the check correctly and a mastered topic stays mastered; a topic due for a check goes back to mastered when its mastery gates are still met, and answering correctly before the interval passes pushes the next check further away. If your latest answer on it is wrong, it needs practice again. Open your assistant and say Keystone review — that is all you need to say to start a review in your assistant.");
  });

  it("pins REVIEW exactly (the due-gates sentence included)", () => {
    expect(REVIEW).toBe("A mastered topic comes back for a quick check after its review interval passes — 3 days when it is first mastered. Answer the check correctly and a mastered topic stays mastered; a topic due for a check goes back to mastered when its mastery gates are still met, and answering correctly before the interval passes pushes the next check further away. If your latest answer on it is wrong, it needs practice again.");
    expect(REVIEW).toContain("goes back to mastered when its mastery gates are still met");
  });

  it("pins MASTERY exactly (the first/second-correct-answer sentence included)", () => {
    expect(MASTERY).toBe("Topics move from not started to started to practising to mastered as you answer questions correctly. Only answers Keystone grades itself — multiple-choice, number and short-answer questions — count toward mastery. Open answers written in your own words are read and graded by your assistant and saved in your record, but they never count toward mastery. To master a topic you need all of these: a score of at least 8; correct answers that count to at least 2 different questions; correct answers on at least 3 different days; and those correct answers spread over time, with the first and last at least 14 days apart or spanning at least 30% of the time since your first answer in that subject. Your score gives a point for each new day with a correct answer and 2 for each new question, and takes 3 off each time a mastered topic needs practice again. Your first correct answer starts a topic; a second correct answer moves it to practising. After a topic needs practice again, wait 2 days before correct answers can master it again. If your latest answer on a mastered topic, or on a topic due for a quick check, is wrong, that topic needs practice again: topics built on it are worth rechecking, and a topic you have not started that needs it first is Not ready yet until it is mastered again. On your dashboard your topics are grouped as Practising, Ready to start, Not ready yet and Mastered.");
    expect(MASTERY).toContain(
      "Your first correct answer starts a topic; a second correct answer moves it to practising."
    );
    expect(MASTERY).not.toContain("practising starts at a score of 3");
  });

  it("pins DASHBOARD and MISTAKES exactly", () => {
    expect(DASHBOARD).toBe("When the dashboard is running, it is a web page in your browser showing today’s topics, your progress group by group, and what each topic still needs. Your assistant shows you its link as a clickable link when it mentions your progress; use the link in a tool result rather than typing an address yourself.");
    expect(MISTAKES).toBe("If a topic was added by mistake, you can retire it: ask your assistant to retire the topic, and it stops appearing in your study lists and progress and no longer holds back topics built on it. Its questions and answers stay in your record, and you can bring the topic back any time if it turns out to be needed. If it is a duplicate of another topic, ask your assistant to merge it into the right one instead: the right topic keeps its progress, and the questions and answers move across to it.");
  });

  it("pins the three ways to start and three example things to say exactly", () => {
    expect(START_WAYS).toEqual(["Paste material you are studying — notes, a chapter or a syllabus — and ask your assistant to turn it into topics and questions.", "Name a topic, such as fractions or the causes of the First World War, and ask your assistant to build that topic and its questions.", "Describe a course you are taking and ask your assistant to outline its topics in the order they build on each other."]);
    expect(EXAMPLES).toEqual(["“Use Keystone: turn these notes into topics and questions, then ask me the first one.”", "“Keystone review: what should I answer today?”", "“What am I stuck on? I’m confused about ratios.”"]);
  });

  it("has the four help sections after the start section", () => {
    expect(GUIDE_SECTIONS.map((s) => s.id)).toEqual(["daily", "mastery", "dashboard", "mistakes"]);
    for (const section of GUIDE_SECTIONS) {
      expect(section.text.length).toBeGreaterThan(40);
    }
  });
});
