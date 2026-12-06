import { readFileSync } from "node:fs";
import { checkTokens } from "@nrynss/chaaya/tokens";
import { contrastGate } from "@nrynss/chaaya/testing";
import { describe, expect, it } from "vitest";

const css = readFileSync(new URL("../app.css", import.meta.url), "utf8");

/** Every foreground over background that the dashboard's markup and styles draw. */
const pairs = [
  ["text", "ground"],
  ["text", "surface"],
  ["text", "sunken"],
  ["dim", "surface"],
  ["dim", "raised"],
  ["dim", "ground"],
  ["faint", "surface"],
  ["accent", "surface"],
  ["accent", "ground"],
  ["accent", "accent-soft"],
  ["on-accent", "accent"],
  ["ok", "surface"],
  ["ok", "ok-soft"],
  ["warn", "surface"],
  ["warn", "warn-soft"],
  ["stop", "surface"],
  ["stop", "stop-soft"],
  ["stop", "ground"]
] as const;

describe("Keystone's theme", () => {
  it("declares every Chaaya role in every theme block", () => {
    expect(checkTokens(css)).toEqual([]);
  });

  it("reaches WCAG AA for every pair the page draws, in all four blocks", () => {
    contrastGate(css, pairs);
  });
});
