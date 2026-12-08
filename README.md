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

## Store benchmark

Run the following from the repository root. Each scale runs in a separate process so it has
its own peak RSS. Use an existing directory with space for thousands of temporary stores
as the data parent. This example uses the current directory.

```sh
cargo build --release --locked -j 2 --bin keystone --test recall \
  && target/release/keystone bench --data . --students 1000 \
  && target/release/keystone bench --data . --students 5000
```

Each run creates its stores in a private `keystone-bench-*` directory under `--data` and removes
that directory on normal exit. An interrupted run can leave the temporary directory behind.
The benchmark creates one day of simulated algebra history with seed 1 and copies it into
an independent store for each student. In a single thread, each student requests up to three
study suggestions, then answers a graded question for the first suggestion. Every fourth
student gives a wrong answer. Both operations use the simulation's end timestamp and go
through a `StoreManager` with capacity 64. Submit includes grading and mastery evaluation.

The timer starts after fixture creation and ends after the last submit, before shutdown and cleanup.
Pairs/s divides students by this wall time, which includes question selection, store opens, and
evictions. Both operation latencies include manager lookup and connection creation. Each `next`
misses the manager cache, and the following `submit` reuses that open store. Fixture copying can
warm the filesystem cache. Percentiles use nearest rank. On Linux, `peak_rss_kib` is the process
high-water mark (`VmHWM` from `/proc/self/status`) through the report, including fixture creation.
Other platforms report peak RSS as unavailable. Results vary with hardware, filesystem cache,
and other machine activity.

A single run on Linux 7.3.7 x86_64, AMD Ryzen 5 3600 (12 logical CPUs), Rust 1.99.1,
Btrfs on NVMe, with the release profile and other activity on the host, produced:

| Students | Elapsed (s) | Pairs/s | Next p50 / p95 / p99 (ms) | Submit p50 / p95 / p99 (ms) | Peak RSS (KiB) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1,000 | 54.526 | 18.34 | 45.898 / 65.844 / 93.657 | 8.330 / 14.126 / 25.091 | 129,536 |
| 5,000 | 381.913 | 13.09 | 66.708 / 111.113 / 159.356 | 8.493 / 27.085 / 39.825 | 131,348 |
