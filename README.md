# Keystone

Keystone is an AI-chat study guide that uses a Relate graph to track what a student has mastered and what they should study next.

## Use case

A student studies a chapter with their AI chat client over MCP. The client uses Keystone's tools
to turn the material into concepts and questions, record answers, and suggest what to study next.
Keystone grades multiple-choice, numeric, and short exact answers. The chat model grades free-text
answers, and Keystone records those separately from mastery evidence. When a student slips on a
prerequisite, Keystone can show which concepts depend on it and explain what to review.

Keystone is being built for the Relate by Neo4j Hackathon. [Organisers’ README template](https://relate.devpost.com/#requirements)

## How it uses Relate

Keystone embeds Relate 1.6 in Rust and uses **single-file mode**. Each student has an independent
`.rl` guide that can be moved or inspected with the Relate CLI. The graph connects study material
to concepts, prerequisite concepts to each other, questions to the concepts they test, and answers
to the mastery changes they support.

Named Cypher queries read and update the graph. Transactions commit grading and its mastery
updates together. Recall uses Relate full-text search, adds vector search when embeddings
are enabled, and follows prerequisite links to explain results. [Graph model and query details](docs/graph-model.md) ·
[Built on Relate](https://keystone.nryn.dev/relate)

## Setup and run

Use a current Rust toolchain with a native linker, Node.js 24 or later, and npm. The walkthrough
was verified with Rust 1.99.1 and Node.js 26.14.0. From the repository root, build the web assets
first so the Rust binary embeds the dashboard. The example serves a writable copy of the sample
from a new temporary directory.

```sh
npm --prefix web ci
npm --prefix web run build
cargo build --locked -j 2 --bin keystone
demo_data=$(mktemp -d)
cp samples/algebra.rl "$demo_data/demo.rl"
target/debug/keystone serve --http --data "$demo_data" --embedder none
```

Open the demo student. The guide has 13 concepts and 276 recorded answers. Select **Decimals**
to see **Fractions** among its prerequisites. The same dashboard shows study recommendations,
mastery history, and the evidence log. Stop the local server with Ctrl-C. [Open the demo dashboard](http://127.0.0.1:7878/students/demo)

The sample walkthrough runs on loopback with local data and needs no AI account or API key.
To study in chat, connect an MCP-capable client to `http://127.0.0.1:7878/students/demo/mcp`.
Configure the AI provider, model, and any credentials in that client. [MCP setup](docs/mcp.md) · [Client setup guide](docs/clients.md)

## Where the data lives

The persistent sample is [`samples/algebra.rl`](samples/algebra.rl). It contains 56 days of
synthetic algebra study and its answer keys. The walkthrough opens the copy at
`$demo_data/demo.rl`. During normal use, Keystone stores one `<student-id>.rl` under
`--data`, which defaults to `data/`.

| Mode or file location | Answer-key access |
| --- | --- |
| Committed sample or a guide shared with someone | Anyone who can open the raw file can read its keys. |
| Local MCP on a student's machine | The student and tools with local file access can read keys directly. MCP returns a key after the corresponding answer is recorded. |
| Local multi-student `--http` | The loopback server has no sign-in. A local MCP client can choose any student ID and receives keys after answers are recorded. The server's study files also hold raw keys. |
| Hosted public mode | A signed-in student can use MCP with their own guide and receives keys after answers are recorded. The operator and readers of the server's study files or backups can read the raw keys. |
| Dashboard | The dashboard serves study data and answer history. Key access is through the raw file or MCP after an answer, as described above. |

The hosted service runs on a Hetzner server in Germany. Each student's study file contains topics,
questions, answer keys, verbatim answers and progress. `<data>/.auth/auth.rl` stores authentication
records, sessions, clients, grants and tokens; GitHub accounts include the login and profile name,
while email accounts include the lower-cased address. Pending email-code records contain code hashes,
not codes, and expire within about 20 minutes. Resend receives the address to deliver sign-in codes.
The operator can read the raw files and backups. Email account IDs in logs are unsalted SHA-256
hashes of lower-cased addresses, so someone who knows an address can match it to its log lines.

From their dashboard, a hosted user can choose **Delete my account** and confirm. This removes their
live study file and authentication records and signs them out. Internal usage-budget and lease records
may remain. Older backups may retain deleted data until expiry, and restoring one may bring it back.
Local snapshots require the operator's root-owned `BACKUP_ENABLED=1` configuration. Off-box copies
also require the encrypted upload configuration and an enabled systemd timer; deployment installs
the timer without activating it. When enabled, the server retains the newest complete snapshot for
each of 14 UTC dates locally. Encrypted copies go to a private EU Cloudflare R2 bucket; its lifecycle
deletes objects 14 days after upload. Hourly uploads skip snapshots older than 24 hours, so uploaded
copies can remain up to about 15 days after capture. An off-box restore still needs verification on
the hosted server. See the hosted
[privacy page](https://keystone.nryn.dev/privacy).

[Key access by mode](docs/graph-model.md#who-can-read-the-answer-keys) · [Hosted MCP setup](docs/mcp.md#hosted-public-mode)

To share the sample without its stored keys, export a copy. The copy keeps the study history,
including verbatim answers, and Keystone disables grading for it.

```sh
export_dir=$(mktemp -d)
target/debug/keystone export --without-keys samples/algebra.rl "$export_dir/algebra-without-keys.rl"
```

## Capabilities and disclosures

- **Open-source libraries.** Relate provides embedded graph storage and queries. The server uses
  rmcp for MCP, Tokio for async I/O, and Axum for HTTP. The frontend uses SvelteKit and Chaaya.
  [Rust dependencies](Cargo.toml) · [Frontend dependencies](web/package.json) · [Apache-2.0 license](LICENSE)
- **Optional services and models.** FastEmbed and ONNX Runtime run the local
  `BAAI/bge-small-en-v1.5` embedding model, downloaded from Hugging Face when enabled. Hosted
  sign-in uses a GitHub OAuth app configured by the operator. [Embedding setup](docs/mcp.md#embeddings) · [Hosted configuration](docs/mcp.md#hosted-public-mode) · [Hosting guide](docs/hosting.md)
- **Significant AI use.** Codex assisted with implementation, review, and tests for the Relate
  upgrade, synthetic sample, keyless export, dashboard panels, benchmark, and documentation.
  Claude Code assisted with the reproduction of the upstream optional-walk performance issue.
  [Relate issue #1424](https://github.com/relatedb/relate/issues/1424)

Work is tracked on the [Keystone project board](https://github.com/users/nrynss/projects/1).

## Sample guide

Run these queries from the repository root with the Relate 1.6 CLI to inspect the committed sample.
[Relate installation](https://relatedb.ai/docs/get-started/install/)

```sh
relate query --read-only --database samples/algebra.rl "MATCH (c:Concept) RETURN c.status AS status, count(*) AS concepts ORDER BY status"
relate query --read-only --database samples/algebra.rl "MATCH (c:Concept) RETURN count(*) AS concepts"
relate query --read-only --database samples/algebra.rl "MATCH (a:Answer) RETURN a.grader AS grader, count(*) AS answers ORDER BY grader"
```

The first query returns six status rows: `due` 1, `mastered` 7, `not_started` 1,
`practising` 2, `seen` 1 and `slipped` 1. The second returns `13`. The last returns
`keystone` 274 and `model` 2. The two model-graded answers are recorded as free-text
responses. Mastery calculations use only Keystone-graded answers.

To regenerate the guide, run this command.

```sh
sample_dir=$(mktemp -d)
target/debug/keystone simulate --out "$sample_dir/algebra.rl" --seed 27 --days 56 --timezone UTC
```

The simulation starts at a fixed date. The store's `Meta.created_at` records the generation
time, so regenerated `.rl` files can differ at the byte level.

## Store benchmark

Run the following from the repository root. Each scale runs in a separate process so it has
its own peak RSS. Use an existing directory with space for thousands of temporary stores
as the data parent. This example uses the current directory.

```sh
cargo build --release --locked -j 2 --bin keystone \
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

## CI and releases

GitHub Actions run two workflows from `.github/workflows/`. Both build the dashboard with the
shared `.github/actions/web-build` action: Node 24, `npm ci`, `npm run check` (svelte-check),
`npm test` (vitest) and `npm run build`; jobs that only need the page pass `checks: "false"`. `web/package.json` has no lint script,
so there is no lint step. The action fails unless `web/build/index.html` exists, so the binary
always embeds the real page rather than the stub.

- **`ci.yml`**, on pull requests and pushes to `main`, except changes that touch only Markdown,
  `docs/`, `LICENSE` or `.gitignore`. Five jobs run side by side:
  - `fmt`: `cargo fmt --check`;
  - `web`: svelte-check, vitest and the page build;
  - `clippy`: `cargo clippy --all-targets -- -D warnings`, with no Node step (build.rs embeds a
    stub, which clippy doesn't need);
  - `test`: `cargo test` and a smoke test that `keystone serve` returns
    `web/build/index.html` at `/`;
  - `e2e`: the Playwright checks in `web/e2e` against the `dashboard_demo` example, driving the
    runner's preinstalled Google Chrome (`PW_CHROME_CHANNEL=chrome`) instead of downloading
    Chromium.

  A newer push to a pull request cancels its older run; runs on `main` always finish.
- **`release.yml`**, on `v1.2.3`-style tags (`v[0-9]*`) and by hand: `cargo build --release` for
  `x86_64-unknown-linux-gnu` (Ubuntu 24.04) and `aarch64-apple-darwin` (macOS 26), a check of
  the run-time libraries, the same smoke test, and a `.tar.gz` with a SHA-256 file per target
  as a workflow artifact. A tag also creates a GitHub Release with those files.

Release binaries link ONNX Runtime statically but need the C++ runtime at run time:
`libstdc++.so.6` (13.2 or later) and glibc 2.39 or later on Linux, so Ubuntu 24.04, Debian 13 or
newer. The macOS binary needs macOS 13.4 or later. Windows is not built. ort's Windows library
always includes DirectML and needs a recent Windows 11, and Keystone has not been run there.

**Caches.** `Swatinem/rust-cache` keeps `~/.cargo` (registry and git) and the dependency part of
`target/`: one cache for `clippy`, and one debug-build cache shared by `test` and `e2e`. Only
runs on `main` save them, because a pull request's cache can't be read by other pull requests
and would push `main`'s out of the 10 GB quota. Release runs restore no Rust cache and save
none: a tag's cache can't be read by later tags. The shared `.github/actions/ort-cache` action
keeps the ONNX Runtime library that `ort` downloads at build time (about 107 MB), keyed on
`Cargo.lock`, so a pull request saves a new entry only when it changes `Cargo.lock`. `setup-node` caches npm's
download cache. CI builds without debug info (`CARGO_PROFILE_DEV_DEBUG=0`,
`CARGO_INCREMENTAL=0`). The integration tests are one binary (`tests/it/main.rs`, one module
per area, run one with `cargo test --test it graph_model::`), because each test binary links
ONNX Runtime and the crate: as 18 binaries they took most of the test build. Without debug info
the whole test build is about 2.5 GB, which fits a standard runner.

**Left out.** The real-model test (`cargo test --test it embed:: -- --ignored`) downloads about
128 MB from Hugging Face, so CI does not run it. Run it locally.

**Secrets.** None. Every npm package, `@nrynss/chaaya` included, comes from the public npm
registry, and the release job uses the workflow's own `GITHUB_TOKEN`.
