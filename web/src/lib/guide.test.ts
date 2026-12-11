import { describe, expect, it } from "vitest";
import {
  ASSISTANT_CTA,
  DAILY,
  DAILY_RHYTHM,
  EXAMPLES,
  GUIDE_SECTIONS,
  MASTERY,
  MISTAKES,
  START_WAYS,
  WHAT
} from "./guide";

/**
 * Pins the mirrored guide text (src/mcp/guide.rs — see guide.ts). The two sentences that
 * must never drift from the Rust original are pinned character for character here; the
 * rest are checked for presence so an accidental edit to a section is visible.
 */
describe("guide mirror of src/mcp/guide.rs", () => {
  it("pins the shared call to action exactly (also web format.ts ASSISTANT_CTA)", () => {
    expect(ASSISTANT_CTA).toBe("Open your assistant and say Keystone review");
  });

  it("pins the daily-rhythm sentence exactly", () => {
    expect(DAILY_RHYTHM).toBe(
      "A little each day works best: mastering a topic takes correct answers that count on at least 3 different days, spread over time, so coming back tomorrow is part of the plan, not falling behind."
    );
    expect(DAILY.startsWith(DAILY_RHYTHM)).toBe(true);
  });

  it("carries the three ways to start and three example things to say", () => {
    expect(START_WAYS).toHaveLength(3);
    expect(EXAMPLES).toHaveLength(3);
    expect(WHAT).toContain("your study record");
  });

  it("states the practising rule as the code applies it", () => {
    expect(MASTERY).toContain(
      "Your first correct answer starts a topic; a second correct answer moves it to practising."
    );
    expect(MASTERY).not.toContain("practising starts at a score of 3");
  });

  it("is honest that topics cannot be deleted yet", () => {
    expect(MISTAKES).toContain("you cannot delete a topic yet");
    expect(MISTAKES).toContain("merge it into the right one");
  });

  it("has the four help sections after the start section", () => {
    expect(GUIDE_SECTIONS.map((s) => s.id)).toEqual(["daily", "mastery", "dashboard", "mistakes"]);
    for (const section of GUIDE_SECTIONS) {
      expect(section.text.length).toBeGreaterThan(40);
    }
  });
});
