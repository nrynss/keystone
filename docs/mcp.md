# MCP server

The student studies in the AI chat they already use; the chat reaches Keystone over MCP
(`src/mcp/`, the official Rust SDK `rmcp`). This page is the contract: how the server runs, every
tool's input and output, and the error codes.

## Running it

```sh
keystone serve --stdio --student ann [--data data] [--addr 127.0.0.1:7878 | --no-dashboard] \
               [--embedder none|hash|bge] [--capacity 64]
```

An MCP client config (Claude Desktop, for example):

```json
{ "mcpServers": { "keystone": {
    "command": "keystone",
    "args": ["serve", "--stdio", "--student", "ann", "--data", "/home/ann/keystone"] } } }
```

`--stdio` is an explicit flag, not inferred from stdin being a pipe: `keystone serve` with no flag
is still the dashboard alone, and a mistyped invocation never silently speaks JSON-RPC.

### Process model

* **One process, one student.** A `.rl` file is locked whole by the process that writes it, so the
  dashboard cannot be a second process. `--stdio` runs the MCP server on stdin/stdout **and** the
  dashboard HTTP server on loopback in the same process, sharing one `StoreManager` and one
  `ChangeFeed`. A second server for the same student fails at startup (`cannot open student`).
  `--student` is validated like every student id (`store::validate_student_id`).
* **The student's store is opened at startup**, so a held lock or an embedding-contract mismatch is
  an immediate error on stderr and a non-zero exit, not a failure on the first tool call.
* **The tool layer is student-agnostic.** `mcp::Tools` takes the student id on every call;
  `mcp::StudyServer` binds one id for stdio. T3.2's per-student HTTP routing reuses `Tools`.
* **Stdout is the MCP channel.** Every log line goes to stderr through the `tracing` subscriber the
  binary installs at startup (`RUST_LOG` filters it; default `info`). That subscriber is also where
  `StoreManager`'s failed-checkpoint warnings go.
* **Logs never carry answer keys at the default level.** `rmcp` logs every whole request and
  response at `debug`, so `RUST_LOG=debug` or `trace` would write answer keys (and the student's
  answers) to stderr. The binary therefore caps the `rmcp` target at `info` unless `RUST_LOG` names
  `rmcp` itself: `RUST_LOG=debug` debugs Keystone without the protocol dump, and
  `RUST_LOG=debug,rmcp=debug` opts in to it, keys included. A test scans stderr at the default
  level for distinctive key values.
* **The dashboard** binds `--addr` (default `127.0.0.1:7878`, loopback only). If that port is taken
  (another student's server, say) it takes a free port on the same address and logs it; tool links
  carry the real port. `--no-dashboard` runs without it, and then tools return no links rather than
  dead ones. `--no-dashboard` together with `--addr` is refused at startup.
* **Writes publish to the feed after their commit**, so the dashboard's SSE stream sees them:
  `submit_answer` publishes `answer` (and `mastery` when the rung moved), `grade_free_text`
  publishes `answer`, `add_material` and `add_concepts` publish `graph`, and the review transitions
  that `next_to_study` / `due_for_review` apply publish `mastery`. `add_questions` publishes nothing
  (the dashboard does not show questions). Refusals publish nothing.
* **Shutdown** on stdin EOF (the client went away), Ctrl-C or SIGTERM: the MCP session ends, new
  tool calls are refused (`shutting_down`) and running ones finish their store work (bounded, 10 s),
  the background sync stops, the dashboard ends its SSE streams and stops, and
  `StoreManager::shutdown` checkpoints the store and releases the lock. Stdin is read through
  `rmcp`'s non-blocking pipe transport, and the runtime's shutdown is bounded, so a signal with
  stdin still open does not hang on a blocking read.
* **Before the handshake.** The SIGTERM/Ctrl-C handlers are installed first thing, and the wait for
  the client's `initialize` races them: a signal while waiting runs the same shutdown (exit 0, logs
  `stopped before the MCP handshake`). Stdin closing before `initialize` (a client that started the
  server and went away) is a clean exit 0 too, logged at `info` as `stdin closed before the MCP
  handshake`; any other initialisation failure is an error and a non-zero exit.

### Connections

Each tool call runs its store work on a blocking thread (Relate is synchronous): it gets the store
from the `StoreManager`, opens **one `StoreConn`** and holds it until the work returns
(`Tools::with_store`), so the cache cannot evict the store (and release its file lock) mid-request.
Nothing in `src/mcp/` opens a database or a connection another way (a test scans the source).

**One writer per student.** Relate refuses a write transaction that overlaps another
(`Conflict`), so a client firing several write tools at once on one student used to see about half
of them fail. `Tools` now serialises writes per student with an async lock (`mcp::WriterLocks`,
`Tools::writers()`, keyed by student id so T3.2's HTTP routing shares it): `add_material`,
`add_concepts`, `add_questions`, `submit_answer`, `grade_free_text`, and `next_to_study` /
`due_for_review` (they apply due reviews) take it; `get_question`, `why`, `at_risk` and
`progress` only read and stay concurrent. A call takes its in-flight permit before the lock, so
`drain` at shutdown waits for queued writers and the lock holder never waits on `drain`. Students
never wait on each other. The background embedding sync does not take the lock, so its writes can
still overlap a tool's; every write path retries a conflict up to 5 times with a short jittered
exponential backoff (`graph::conflict_backoff`: 2 ms doubling per retry, plus up to as much again
in jitter).

### Time and ids

Tools use the wall clock (`time::now_utc`) for `answered_at`, review checks and so on. The clock
is injected (`mcp::Clock`, `Arc<dyn Fn() -> String>`), so tests run on fixed or stepped times.
The server makes answer, mastery-change and (when omitted) question ids as `{kind}-{prefix}-{n}`,
where the prefix is the process start time in base 36: unique across restarts and within a run.

### Embeddings

No T3.1 tool searches concepts, so the default is `--embedder none`: no model is loaded and nothing
is downloaded; new stores get the default (BGE) embedding contract and concepts stay unembedded
until a process with `bge` syncs them.

* `--embedder bge` (`BAAI/bge-small-en-v1.5` through fastembed): the weights (about 128 MB) are
  downloaded **on first use**, into `FASTEMBED_CACHE_DIR` if set, else `HF_HOME`, else
  `.fastembed_cache` in the working directory. The model is loaded by the background sync task at
  startup, never on a request; until it is loaded, concepts wait, and if it fails to load, syncing
  is off for that process (logged).
* `--embedder hash` (`HashEmbedder`, hashed words, 384 dims): no model, for tests and offline use.
  A store created with it is bound to it by its embedding contract; a BGE store refuses it and a
  hash store refuses `bge`, at startup. Because that binding is permanent, starting with
  `--embedder hash` on a student who has no store yet logs a warning that the new store is bound
  to the test embedder.

**Writes and syncs.** `add_concepts` commits the graph change (`graph::add_concepts`) and returns;
it never runs a sync, because `sync_embeddings` has no cap and holds its connection while the model
runs. Instead it queues the student on the background sync (`mcp::Syncer`), which runs
`embed::sync_embeddings` on its own thread and `StoreConn`, coalescing requests. The server also
queues one sync at startup, so a backlog (concepts written while no embedder was configured, or a
sync that failed) is repaired off the request path. No tool renames concepts in T3.1; when one does
(through `embed::update_concept`), note that it returns `UpdatedConcept { updated, embedded }`:
once `updated` is true the rename has committed even if `embedded` is an `Err`, so the tool must
report success (the next sync repairs the vector).

## Tools

All inputs are JSON objects with `additionalProperties: false`; unknown fields, wrong types and
unknown question kinds are refused before the tool runs, as an `invalid_input` tool error whose
message starts `failed to deserialize parameters`. Every id the client passes
(concept, material, question, answer) follows `grade::check_id`: 1 to 64 of `a-z`, `0-9`, `-`, `_`,
starting with a letter or digit (`^[a-z0-9][a-z0-9_-]{0,63}$`). The schema states every bound and
the tool checks it again.

Text is refused (`invalid_input`, naming the field and the code point) if it holds a control
character (NUL included) or a bidi control (U+202A-U+202E, U+2066-U+2069), which could hide or
reorder what the dashboard shows. One-line text (material titles, concept names, choice ids and
texts, `correct_choice`, accepted answers) allows no control character at all; multi-line text
(material `source`, concept `description`, question `prompt`, `rubric`, the student's `answer`)
allows newline, carriage return and tab.

Results are returned as `structuredContent` (and the same JSON as text). Most carry `links`
(`page`: the dashboard page, `api`/`answers`: the JSON behind it) when the dashboard runs:

| link | URL |
|---|---|
| student page | `http://127.0.0.1:PORT/students/{student}` |
| concept page | `http://127.0.0.1:PORT/students/{student}?concept={id}` (the SPA selects it) |
| concept JSON | `http://127.0.0.1:PORT/api/students/{student}/concepts/{id}` (history included) |
| answer log | `http://127.0.0.1:PORT/api/students/{student}/answers` |

| tool | input | output |
|---|---|---|
| `add_material` | `id`, `title` (1-200), `source` (≤ 20 000, optional) | `material_id`, `title` (the **stored** title), `created`. An existing id keeps its stored fields (`created: false`, the input title ignored) and publishes nothing |
| `add_concepts` | `concepts`: 1-100 of `{id, name (1-200), description (≤ 4000), prerequisites (≤ 32 ids), materials (≤ 32 ids)}` | `new_concepts`, `existing_concepts` (each `{id, links}`), `new_requires`, `existing_requires` (`{concept, requires}`), `dependents_changed`, `embedding` (`queued` or `off`). All or nothing; prerequisites and materials may be earlier entries or stored ones; a prerequisite or material repeated within one concept counts once. Publishes `graph` only when a concept or edge is new |
| `add_questions` | `questions`: 1-50, each `{kind, id?, concept_id, prompt (1-4000), ...}`: `mcq` + `choices` (2-10 of `{id, text}`) + `correct_choice`; `numeric` + `value` + `tolerance` (≥ 0, default 0); `short_exact` + `accepted` (1-20, each ≤ 200) + `case_sensitive` (default false); `free_text` + `rubric` (1-4000) | `questions`: `{id, concept_id, kind, links}`. **No key.** All or nothing; an existing question id is `already_exists` (keys are fixed once made) |
| `get_question` | `question_id` | `question_id`, `concept_id`, `kind`, `prompt`, `choices`, `answer_with` (how to answer). **Never a key** |
| `submit_answer` | `question_id`, `answer` (the student's words, ≤ 4000) | `answer_id`, `concept_id`, `kind`, `correct` (`null` for free text), `grader` (`keystone` / `model`), `counts_as_evidence`, `day`, `key` (now that it is answered), `mastery` (`status`, `changed`, `transition {from, to, at, reason, evidence, cooldown_until}`, `score`, `distinct_questions`, `distinct_days`, `slips`, `spread_met`, `gates_met`, `in_cooldown`, `cooldown_until`, `review_interval_days`, `due_at`; `null` for free text), `next_step` (free text) |
| `grade_free_text` | `answer_id`, `correct` | `answer_id`, `correct`, `counts_as_evidence: false` |
| `next_to_study` | `limit` (1-50, default 5) | `items`: `{concept_id, name, status, dependents, evidence_count, last_practiced_at, days_since_last_practice, rests_on_path, explanation, links}` in `study::next_to_study` order; `newly_due` (review transitions it applied first); `note` when empty |
| `why` | `concept_id` | `study::why`: status, dates, `evidence_count`, `direct_prerequisites`, `required_by`, `gates` (`distinct_days`, `distinct_questions`, `spread`, `score`, `cooldown`, each with current, required and met), `prerequisites`, `blocking`, `blocking_chains` |
| `at_risk` | `limit` (1-100, default 20) | `at_risk` (`study::at_risk`: mastered concepts with `slipped_prerequisites`, each with its `path`), `total`, `load_bearing` (`study::load_bearing_warnings` with their `message`), `total_load_bearing` |
| `due_for_review` | `limit` (1-100, default 20) | `due`: `{concept_id, name, dependents, review_interval_days, due_at, links}`, most depended on first; `total`; `newly_due`: the `mastered -> due` transitions it applied (`{concept_id, from, to, at, reason}`) |
| `progress` | none | `concepts {total, by_status}` (every rung), `questions`, `answers {total, keystone_graded {total, correct, wrong}, model_graded {total, correct, wrong, ungraded}, first_at, last_at}`, `review {due, becoming_due}` |

`next_to_study` and `due_for_review` first apply `mastery::apply_due_reviews` (a write): a mastered
concept whose review interval has elapsed becomes `due`, with a `MasteryChange` saying why, so the
study order sees it. `progress` only reads; its `becoming_due` counts those not yet moved.

### Answers and keys

`submit_answer` calls `mastery::submit_and_evaluate`, which records the answer with
`grade::submit_answer` (never the `submit_answer` query by name: that query trusts its parsed
answer to match the verbatim text) and evaluates the ladder, in one transaction it commits itself.
The tool's connection never has a transaction open, so when that call returns `Ok` the answer is
committed; only then is the key put in the result. A refused answer (`invalid_answer`: not an
option, not a number, empty) records nothing and shows no key. No other tool returns key data;
a test scans every tool's output, refusals included, for distinctive key values before and after
other questions are answered.

### Free text

A `free_text` answer is recorded ungraded with grader `model`, and `submit_answer` returns its
rubric. The model grades it against the rubric and records that with `grade_free_text` (once per
answer). Model-graded answers stay in the answer log and in `progress`, but **never count as
mastery evidence**: they never move a rung, and `why`'s `evidence_count` does not include them.
(A separate tool, rather than a `correct` argument on `submit_answer`, because the model should see
the rubric only after the student has answered.)

## Errors

A refusal is a tool result with `isError: true` and structured content
`{"code": "...", "error": "..."}`. `code` is stable; `error` is for people. Nothing is written by a
refused call.

| code | when |
|---|---|
| `invalid_id` | a concept, material, question, answer or student id outside the id rule |
| `invalid_input` | arguments that do not match the schema, an empty required text, a duplicate id within one call, a `limit` out of range |
| `input_too_large` | a text longer than its bound, or a list with too many entries |
| `invalid_question` | a question that cannot be made (mcq key not an option, two options with one id, negative tolerance, empty rubric, ...) |
| `invalid_answer` | an answer that cannot be graded (not an option, not a number, empty); nothing recorded, ask again |
| `already_exists` | `add_questions` with an id already stored |
| `unknown_concept` / `unknown_material` / `unknown_question` | no such id in the store |
| `not_applied` | `grade_free_text` for an answer that is unknown, not free text, or already graded |
| `cycle` / `self_requires` | a prerequisite that would make the concept graph cyclic |
| `conflict` | the change still overlapped another write after 5 backoff retries; nothing was applied, retry. Tool writes on one student are serialised, so this is rare: only a sustained race with the background embedding sync (or, later, another writer outside the tool layer) produces it |
| `embedding_mismatch` | the store was embedded with another model |
| `shutting_down` | the server is shutting down |
| `internal` | anything else; the cause is in the server log, not the response |

**Echoed input is bounded.** An error that quotes the caller's input (an id, an mcq answer that is
not an option, a number that does not parse) shows at most its first 64 characters followed by its
length, as in `aaaa... (1000000 characters)`, and every `error` message is capped at 500
characters. A refused 1 MB argument gets a short reply.

**What rmcp does before a tool runs.** Some malformed input never reaches Keystone, and `rmcp`
(3.12) handles it its own way: a line on stdin that is not JSON-RPC is skipped (logged by `rmcp`,
no response), and a request nested too deeply for its parser (about 500 levels of arrays) is
dropped with no response at all, so a client sending one waits on its own timeout. The session
carries on in both cases.
