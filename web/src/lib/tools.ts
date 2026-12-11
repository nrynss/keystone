import snapshot from "./tools.json";

/**
 * The MCP tool reference, rendered on the landing page and /help#tools.
 *
 * `name` and `description` are a snapshot of the server's tool list at build time of this
 * file: a Rust test (tests/it/mcp.rs, `tool_reference_snapshot_matches_the_server`)
 * compares them, sorted by name, against the live router and fails on any drift — add or
 * rename a tool in src/mcp/mod.rs and that test says to refresh tools.json. `inputs` and
 * `example` are authored for the page and are not compared. Display order is alphabetical,
 * matching the snapshot order.
 */
export interface ToolReference {
  name: string;
  description: string;
  inputs: string;
  example: string;
}

export const TOOLS: ToolReference[] = snapshot as ToolReference[];
