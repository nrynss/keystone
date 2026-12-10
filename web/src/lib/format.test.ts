import { describe, expect, it } from "vitest";
import { failureText } from "./format";

describe("failureText", () => {
  it("names a student that does not exist", () => {
    expect(failureText({ code: "not_found", message: "no student `bo`" }, "bo")).toBe("No student called “bo”.");
  });
  it("explains a store held by another Keystone process, without the server's wording or a path", () => {
    const text = failureText({ code: "store_in_use", message: "anything" }, "ann");
    expect(text).toBe(
      "This student's store is open in another Keystone process; close that session or use its dashboard."
    );
    expect(text).not.toContain("Could not load");
  });
  it("shows the server's message for anything else", () => {
    expect(failureText({ code: "internal", message: "internal error" }, "ann")).toBe("Could not load: internal error");
  });
});
