# Keystone

A study guide where mastery has to be earned. The student studies in the AI chat they already use, over MCP; Keystone keeps the study record in a Relate graph, decides what is really mastered, and shows it on a dashboard that reads the store directly.

Work is tracked on the project board: one milestone per phase, one issue per task.

The read-only dashboard (`keystone serve`, `web/`) is described in `docs/dashboard.md`.

The MCP server (`keystone serve --stdio --student ID` for one student on stdin/stdout, or `keystone serve --http` for every student over streamable HTTP at `http://127.0.0.1:7878/students/{student}/mcp`, `src/mcp/`, `src/serve.rs`), its study tools and error codes are described in `docs/mcp.md`.

Hosted mode (`keystone serve --http --public-host keystone.nryn.dev`, off by default) puts the same server on the internet: students sign in with GitHub through OAuth (Keystone is the MCP authorization server), MCP is at `https://keystone.nryn.dev/mcp` for claude.ai custom connectors, and each student sees only their own store. Sign-up is open unless an allowlist (`--allow-github-id`, `--allow-github-login`) is set. Setup, configuration, abuse limits and the threat model are in `docs/mcp.md` (*Hosted: public mode*) and `docs/graph-model.md`.

## Sample guide

[`samples/algebra.rl`](samples/algebra.rl) is a synthetic 56-day algebra study history
generated with `keystone simulate`. To inspect it directly, install Relate 1.6 and run these
commands from the repository root.

```sh
relate query --database samples/algebra.rl "MATCH (c:Concept) RETURN c.status AS status, count(*) AS concepts ORDER BY status"
relate query --database samples/algebra.rl "MATCH (c:Concept) RETURN count(*) AS concepts"
relate query --database samples/algebra.rl "MATCH (a:Answer) RETURN a.grader AS grader, count(*) AS answers ORDER BY grader"
```

The first query returns six status rows: `due` 1, `mastered` 7, `not_started` 1,
`practising` 2, `seen` 1 and `slipped` 1. The second returns `13`. The last returns
`keystone` 274 and `model` 2. The two model-graded answers are recorded as free-text
responses. Mastery calculations use only Keystone-graded answers.

To regenerate the guide, run this command.

```sh
keystone simulate --out /tmp/algebra.rl --seed 27 --days 56 --timezone UTC
```

The simulation starts at a fixed date. The store's `Meta.created_at` records the generation
time, so regenerated `.rl` files can differ at the byte level.
