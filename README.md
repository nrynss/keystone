# Keystone

A study guide where mastery has to be earned. The student studies in the AI chat they already use, over MCP; Keystone keeps the study record in a Relate graph, decides what is really mastered, and shows it on a dashboard that reads the store directly.

Work is tracked on the project board: one milestone per phase, one issue per task.

The read-only dashboard (`keystone serve`, `web/`) is described in `docs/dashboard.md`.

The MCP server (`keystone serve --stdio --student ID` for one student on stdin/stdout, or `keystone serve --http` for every student over streamable HTTP at `http://127.0.0.1:7878/students/{student}/mcp`, `src/mcp/`, `src/serve.rs`), its study tools and error codes are described in `docs/mcp.md`.

Hosted mode (`keystone serve --http --public-host keystone.nryn.dev`, off by default) puts the same server on the internet: students sign in with GitHub through OAuth (Keystone is the MCP authorization server), MCP is at `https://keystone.nryn.dev/mcp` for claude.ai custom connectors, and each student sees only their own store. Sign-up is open unless an allowlist (`--allow-github-id`, `--allow-github-login`) is set. Setup, configuration, abuse limits and the threat model are in `docs/mcp.md` (*Hosted: public mode*) and `docs/graph-model.md`.
