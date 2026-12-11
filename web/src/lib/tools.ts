import snapshot from "./tools.json";

/**
 * The MCP tool reference, rendered on the landing page and /help#tools.
 *
 * `name`, `description` and `annotations` are a snapshot of the server's tool list at
 * build time of this file: a Rust test (tests/it/mcp.rs,
 * `tool_reference_snapshot_matches_the_server`) compares them, sorted by name, against
 * the live router and fails on any drift — add or rename a tool in src/mcp/mod.rs and
 * that test says to refresh tools.json. `inputs` and `example` are authored for the page
 * and are not compared. Display order is alphabetical, matching the snapshot order.
 * The landing page shows a "Read-only" or "Writes" tag from `annotations.readOnlyHint`
 * (the same hint clients like ChatGPT use to decide whether to ask before running a
 * tool; #78).
 */
export interface ToolAnnotations {
  readOnlyHint: boolean;
  destructiveHint: boolean;
  idempotentHint: boolean;
  openWorldHint: boolean;
}

export interface ToolReference {
  name: string;
  description: string;
  annotations: ToolAnnotations;
  inputs: string;
  example: string;
}

export const TOOLS: ToolReference[] = snapshot as ToolReference[];
