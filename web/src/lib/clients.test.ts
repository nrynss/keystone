import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { CLIENTS, HOSTED_URL } from "./clients";

/**
 * Drift gate against docs/clients.md (the #12 matrix): every card's status must match its
 * matrix row, and every card's check sentence must appear in that file. If the matrix
 * changes, this test fails until the cards are updated to match — statuses are never
 * rounded up on the page.
 */
const clientsMd = readFileSync(new URL("../../../docs/clients.md", import.meta.url), "utf8");
// The docs wrap lines mid-sentence; fragments are matched against the unwrapped text.
const clientsMdFlat = clientsMd.replace(/\s+/g, " ");

function matrixRow(client: string, transport: string): string {
  const line = clientsMd
    .split("\n")
    .find((l) => l.startsWith(`| ${client} | ${transport} |`));
  if (!line) throw new Error(`no matrix row for ${client} (${transport}) in docs/clients.md`);
  return line;
}

describe("connect guide cards against docs/clients.md", () => {
  const expected: [id: string, client: string, transport: string, statusWord: string][] = [
    ["claude", "Claude (web, Desktop, mobile)", "remote connector", "connected"],
    ["chatgpt", "ChatGPT", "remote connector", "connected"],
    ["gemini", "Gemini app", "remote connector", "parked"],
    ["grok", "Grok", "remote connector", "connected"],
    ["claude-code", "Claude Code", "stdio", "verified"],
    ["codex", "Codex CLI", "stdio", "verified"],
    ["opencode", "opencode", "stdio", "verified"],
    ["gemini-cli", "Gemini CLI", "stdio", "untested"],
    ["cursor", "Cursor", "stdio", "untested"],
    ["vscode", "VS Code", "stdio", "untested"]
  ];

  it("matches every matrix status, without rounding up", () => {
    for (const [id, client, transport, statusWord] of expected) {
      const row = matrixRow(client, transport);
      expect(row.toLowerCase(), `${client} row`).toContain(statusWord);
      const card = CLIENTS.find((c) => c.id === id);
      expect(card, `card ${id}`).toBeDefined();
      expect(card!.status, `${client} card status`).toBe(statusWord);
    }
    // The opencode remote row is connected too; the card's note must say exactly that
    // (verified is the stdio row only — joining the transports under one "verified"
    // would round the remote result up).
    expect(matrixRow("opencode", "remote").toLowerCase()).toContain("connected");
    expect(CLIENTS.find((c) => c.id === "opencode")!.note).toBe(
      "Verified with 2.4.6 over stdio (2026-12-10); connected against the hosted server with 2.5.0 (2026-12-11)."
    );
  });

  it("keeps Claude Desktop on your own machine honestly untested", () => {
    const row = matrixRow("Claude Desktop", "stdio");
    expect(row.toLowerCase()).toContain("untested");
    const claude = CLIENTS.find((c) => c.id === "claude")!;
    expect(claude.steps.join(" ")).toContain("claude_desktop_config.json");
    expect(claude.steps.join(" ")).toContain("untested");
    expect(clientsMd).toContain("claude_desktop_config.json");
  });

  it("keeps each card's check sentence in docs/clients.md", () => {
    // The fragment(s) of the check that must appear verbatim in the docs — every clause
    // of the docs' check, so a card cannot silently drop part of it.
    const fragments: Record<string, string[]> = {
      claude: ["ask for `progress`"],
      chatgpt: [
        "select the plugin with `@`",
        "ask it to run the `progress` tool",
        "Allow low-risk tools",
        "ran without a tool confirmation on the hosted server on 2026-12-11"
      ],
      gemini: ["pick the app, ask for `progress`", "asks you to confirm write actions"],
      grok: ["ask for `progress` in a chat"],
      "claude-code": ["claude mcp list", "claude mcp get keystone` shows one"],
      codex: [
        "codex mcp list",
        "codex mcp get keystone` shows the command and arguments Codex will run"
      ],
      opencode: ["opencode mcp list"],
      "gemini-cli": ["gemini mcp list"],
      cursor: ["Available Tools", "MCP Logs"],
      vscode: ["MCP: List Servers", "does not prove a session can use it"],
      "self-hosted": ["serve --stdio --student ann"]
    };
    for (const card of CLIENTS) {
      const cardFragments = fragments[card.id];
      expect(cardFragments, `check fragments for ${card.id}`).toBeDefined();
      for (const fragment of cardFragments) {
        expect(clientsMdFlat, `${card.id} check in docs`).toContain(fragment);
        expect(
          card.check.replaceAll("`", "").toLowerCase(),
          `${card.id} check shown on the card`
        ).toContain(fragment.replaceAll("`", "").toLowerCase());
      }
    }
  });

  it("uses the verified ChatGPT CIMD setup without manual registration", () => {
    const chatgpt = CLIENTS.find((c) => c.id === "chatgpt")!;
    expect(chatgpt.steps.join(" ")).toContain("Client Identifier Metadata Document (CIMD)");
    expect(chatgpt.note).toContain("2026-12-11");
    expect(chatgpt.check).toContain("`progress`");
    expect(chatgpt.steps.join(" ")).not.toMatch(/register the client yourself|User-Defined OAuth Client/i);
    expect(CLIENTS.find((c) => c.id === "gemini")!.status).toBe("parked");
  });

  it("uses the hosted URL the docs use", () => {
    expect(HOSTED_URL).toBe("https://keystone.nryn.dev/mcp");
    expect(clientsMd).toContain(HOSTED_URL);
    for (const card of CLIENTS.filter((c) => c.copyText === HOSTED_URL)) {
      expect(["claude", "chatgpt", "gemini", "grok"]).toContain(card.id);
    }
  });
});
