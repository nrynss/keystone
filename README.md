# Keystone

A study guide where mastery has to be earned. The student studies in the AI chat they already use, over MCP; Keystone keeps the study record in a Relate graph, decides what is really mastered, and shows it on a dashboard that reads the store directly.

Work is tracked on the project board: one milestone per phase, one issue per task.

The read-only dashboard (`keystone serve`, `web/`) is described in `docs/dashboard.md`.

The MCP server (`keystone serve --stdio --student ID` for one student on stdin/stdout, or `keystone serve --http` for every student over streamable HTTP at `http://127.0.0.1:7878/students/{student}/mcp`, `src/mcp/`, `src/serve.rs`), its study tools and error codes are described in `docs/mcp.md`.
