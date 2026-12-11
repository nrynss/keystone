import { readFileSync, readdirSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { OMISSION, QUERY_FILE_COUNT, RELATE_EXAMPLES } from "./relate";

/**
 * Pins the /relate page's query excerpts to the files they are quoted from, and its
 * query-file count to the directory. Each excerpt, split at its "// …" omission markers,
 * must appear as contiguous blocks in its named queries/<file>.cypher, in file order: a
 * line copied from elsewhere in the file, or an unmarked gap inside a block, fails here
 * until the excerpt (and any sample return that depended on it) is updated. If a query
 * file is added or removed, QUERY_FILE_COUNT must be updated to match — that failure is
 * the point.
 */
const queriesDir = new URL("../../../queries", import.meta.url);

describe("relate page excerpts", () => {
  it("counts the named query files exactly", () => {
    const counted = readdirSync(queriesDir).filter((f) => f.endsWith(".cypher")).length;
    expect(QUERY_FILE_COUNT).toBe(counted);
  });

  it("quotes each excerpt as contiguous, in-order blocks from its query file", () => {
    for (const example of RELATE_EXAMPLES) {
      const lines = readFileSync(new URL(example.queryFile, `${queriesDir.href}/`), "utf8").split("\n");
      expect(lines.length).toBeGreaterThan(0);

      const segments: string[][] = [[]];
      for (const line of example.excerptLines) {
        if (line === OMISSION) segments.push([]);
        else segments[segments.length - 1].push(line);
      }

      let cursor = 0;
      for (const segment of segments.filter((s) => s.length > 0)) {
        let found = -1;
        for (let i = cursor; i + segment.length <= lines.length && found < 0; i++) {
          if (segment.every((line, j) => lines[i + j] === line)) found = i;
        }
        expect(
          found,
          `${example.queryFile}: excerpt block not contiguous (from line ${cursor + 1}): ${JSON.stringify(segment[0])}`
        ).toBeGreaterThanOrEqual(0);
        cursor = found + segment.length;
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
