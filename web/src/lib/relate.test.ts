import { readFileSync, readdirSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { OMISSION, QUERY_FILE_COUNT, RELATE_EXAMPLES } from "./relate";

/**
 * Pins the /relate page's query excerpts to the files they are quoted from, and its
 * query-file count to the directory. Every non-omission excerpt line must appear verbatim
 * in its named queries/<file>.cypher; if a query changes, this fails until the excerpt (and
 * any sample return that depended on it) is updated. If a query file is added or removed,
 * QUERY_FILE_COUNT must be updated to match — that failure is the point.
 */
const queriesDir = new URL("../../../queries", import.meta.url);

describe("relate page excerpts", () => {
  it("counts the named query files exactly", () => {
    const counted = readdirSync(queriesDir).filter((f) => f.endsWith(".cypher")).length;
    expect(QUERY_FILE_COUNT).toBe(counted);
  });

  it("quotes every excerpt line verbatim from its query file", () => {
    for (const example of RELATE_EXAMPLES) {
      const lines = readFileSync(new URL(example.queryFile, `${queriesDir.href}/`), "utf8").split("\n");
      expect(lines.length).toBeGreaterThan(0);
      for (const line of example.excerptLines) {
        if (line === OMISSION) continue;
        expect(lines, `${example.queryFile}: missing excerpt line: ${JSON.stringify(line)}`).toContain(line);
      }
    }
  });

  it("has the worked examples in the page's order, each with an omission-marked excerpt", () => {
    expect(RELATE_EXAMPLES.map((e) => e.id)).toEqual(["next", "why", "at-risk", "recall", "evidence"]);
    for (const example of RELATE_EXAMPLES) {
      expect(example.excerptLines.length).toBeGreaterThan(1);
      expect(example.result.length).toBeGreaterThan(0);
    }
  });
});
