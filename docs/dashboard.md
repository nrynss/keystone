# Dashboard

A read-only page over the student stores, served by `keystone serve` (`src/dashboard/`, `web/`).
It runs in the same process as the writer because a `.rl` file is locked whole by whichever
`Database` has it open; the dashboard shares the `StoreManager`. No sign-in and no editing, so it
binds to `127.0.0.1` or `[::1]` only (`keystone serve` refuses anything else, other loopback
addresses included, since the Host check below would refuse every request to them).

```sh
keystone serve --data data --addr 127.0.0.1:7878   # then open http://127.0.0.1:7878/
```

`keystone serve --stdio --student ID` runs the MCP server and this dashboard together in one
process (`docs/mcp.md`); MCP tool results link to its pages.

**Public mode** (`keystone serve --http --public-host HOST`, `docs/mcp.md`, *Hosted*) serves the
same page and API on the public host, behind GitHub sign-in (`/auth/login`, a
`__Host-keystone-session` cookie: `HttpOnly`, `Secure`, `SameSite=Lax`). A signed-in student sees
**only their own store**: `/api/students` lists just them (once their store exists), any other
student's API path is 404 (the same as a student who does not exist), an API request without a
session is 401 `unauthenticated`, and only a GET of a real page (`/` or `/students/{id}`) without
one is redirected to sign in; every other unknown path, `/.well-known/…` included, is a plain 404,
so probing the server starts no sign-in. Signing out is a POST with the CSRF token from
`/auth/me`. The API stays read-only; nothing else writes.

Event streams in public mode: an account may hold **4 at once** (the fifth is 429
`too_many_streams`); a stream carries only its own student's changes, and its `resync` comes
from a per-student channel, so falling behind says nothing about other students' activity. A
stream **ends when its session does**: at once on sign-out or when a newer sign-in of the
same account pushes the session out (10 sessions per account), and within 30 s when the session
expires or is deleted. An account taken off the allowlist (a restart) cannot open new streams.

## API

All `GET` / `HEAD`, JSON, built from the named read queries (other methods receive JSON
`405 method_not_allowed` with an `Allow` header on both `/api/*` and page routes). Never any
`AnswerKey` data (`read_question_key` and `reveal_key` are not reachable from the dashboard).

| route | body |
|---|---|
| `/api/students` | `{"students": [id]}` from the regular `.rl` files in the data directory |
| `/api/students/{id}/concepts` | `{"student", "concepts": [{id, name, status, dependents}], "edges": [{from, to}]}` |
| `/api/students/{id}/concepts/{cid}` | the concept, `history`, and transitive `prerequisites` / `dependents` |
| `/api/students/{id}/answers?limit=N` | `{"student", "total", "answers"}`, newest first (default 200, at most 1000) |
| `/api/students/{id}/panels?concept=ID` | read-only study, risk, due, question prompts, mastery history and selected concept gates |
| `/api/students/{id}/events` | server-sent events (below) |

Errors: `{"code", "error"}` with 400 `bad_student_id`, 404 `not_found`, 403 `forbidden_host`,
405 `method_not_allowed`, 409 `store_in_use`, 503 `shutting_down`, 500 `internal`.

**`store_in_use` (409).** Another Keystone process holds the student's store: a `.rl` file is
locked whole by the `Database` that has it open, so a separate `keystone serve` cannot read a
student whose `serve --stdio` session (started by a chat client) is running. Relate reports
`Locked`; `StoreManager` turns it into `Error::StoreInUse` and the body is always
`{"code":"store_in_use","error":"this student's store is open in another Keystone process; close
that session or use its dashboard"}`, never the file's path. 409 rather than 503 with
`Retry-After`: the conflict lasts as long as that study session, not a moment, and nothing about
this server is unavailable, so a retry hint would only invite polling. Nothing is cached on the
refusal, so the next request after the other process exits succeeds; the page says the same
sentence and its minute refresh picks the data up once the session ends. The fix is to use the
dashboard of the process that holds the store (`--stdio` serves one, see
[clients.md](clients.md#the-one-process-rule)). `/api/students` only reads the directory, so it
still lists the student; `/events` opens without the store, so a stream may be open while the JSON
is refused.

A GET never creates a store: an unknown student (or a directory or symlink named `<id>.rl`) is a 404, checked via
`symlink_metadata` and opened via `StoreManager::existing_store` (which re-checks under the slot
lock). Relate's `Database::open` has no open-without-create flag, so a file deleted in the
microsecond between that lock-held check and `Database::open` would still create an empty store;
closing that tiny window requires an upstream flag.

Relate is synchronous, so each request runs in `spawn_blocking`; no connection is held across an
`.await`.

Requests whose `Host` header is missing, empty, duplicated, has a non-numeric or out-of-range
port, or is not `localhost`, `127.0.0.1` or `[::1]` get 403 (DNS rebinding). There is
no CORS header. Responses carry `nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy`
(`same-origin` for the page, so nothing leaks cross-site and a same-origin form would carry a
real `Origin`; `no-referrer` for JSON and the rest), a
`frame-ancestors 'none'` CSP, and API responses are `no-store`. The page's own CSP is a `<meta>`
tag that SvelteKit writes with hashes (`script-src 'self'` plus its one bootstrap script).

## Live updates: the change feed

`dashboard::ChangeFeed` is a `tokio::sync::broadcast` of `{student_id, kind}`. **A writer makes
one call after its transaction commits** (T3.1's `submit_answer` tool, mastery changes, graph
edits):

```rust
feed.publish(student_id, ChangeKind::Answer); // or ChangeKind::Mastery / ChangeKind::Graph
```

`keystone serve` creates the feed and gives it to `dashboard::serve`; `keystone serve --stdio`
hands the same `ChangeFeed` (it is `Clone`) to the MCP tools, which publish after each commit
(`docs/mcp.md`, "Process model"). Publishing never blocks or fails; with no
dashboard open it is dropped.

The SSE stream for a student writes `: ready` first (so the response head is flushed once the
subscription exists), then `event: change` with `data: {"student_id","kind"}` per change of that
student, `event: resync` if the client fell behind, and a keep-alive comment every 20 s. Frames
have **no `id:` line**: there is no replay buffer, so there is nothing for `Last-Event-ID` to
resume from, and ids restarting with the process would be dropped by a client holding an old
cursor. Events are only a hint to refetch the JSON, and the client recovers by refetching every
time the stream opens.

On shutdown (for example Ctrl-C in `keystone serve`), `dashboard::serve` triggers its `Shutdown`
signal so every open SSE stream ends promptly and new stream requests get 503 `shutting_down`.
Without that, an open stream would hold the HTTP server open indefinitely and prevent
`StoreManager::shutdown` from checkpointing and closing the `.rl` stores.

## The page

`web/` is a SvelteKit 3 / Svelte 5 / TypeScript single-page app (adapter-static, `fallback:
index.html`) on `@nrynss/chaaya` 0.6: `createApi` with a `parseError` for our error body,
`createEventStream` (named SSE over `fetch`, not `EventSource`) with `catchUp` refetching the
snapshot on every open, `reactive`/`attach`, the three-state `theme`, and the token contract with
Keystone's own values in `web/src/app.css`. Answers are rendered as text only.

### Building, and how the binary embeds it

`npm run build` in `web/` writes `web/build/` (git-ignored). `build.rs` sets `KEYSTONE_WEB_DIR`
to `web/build` if it holds an `index.html`, otherwise to a one-file stub in `OUT_DIR` that says how
to build the page, and `rust-embed` (with `debug-embed`, so debug and release behave alike) embeds
that directory. Release builds without `web/build/index.html` print a Cargo build warning. So
`cargo build` and `cargo test` work with no Node installed; the JSON API works
either way. Paths without a file extension get `index.html` (client-side routes); a missing
file is 404. Embedding happens at compile time, so **build the page first, then cargo**:

```sh
cd web && npm ci && npm run build && cd ..   # Node >= 24
cargo build --release
```

`cargo` reruns `build.rs` when `web/build` changes. For page development, run
`cargo run --example dashboard_demo -- 127.0.0.1:7878` and `npm run dev` in `web/` (Vite proxies
`/api` to port 7878).

### Tests

- Rust: `cargo test --test it dashboard::` (API, SSE, hardening, the page and its fallback; the
  Done-when test is `sse_client_hears_an_answer_and_a_fresh_fetch_shows_it`).
- `cd web && npm test`: vitest (error parser, the live-refresh logic against the exact SSE bytes
  the server writes, Chaaya's `contrastGate` and `checkTokens` on `app.css`). `npm run check` is
  svelte-check.
- `cd web && npm run build && (cd .. && cargo build --example dashboard_demo --example
  public_demo) && npx playwright test`: drives the real binary in Chromium; a page loads a
  student, an answer is submitted by the writer, the page updates with no reload; axe finds no
  serious violation in both themes. `e2e/public.spec.ts` runs public mode (`public_demo`) behind
  a TLS proxy with a throwaway `openssl` certificate and submits Keystone's own sign-in, consent
  and sign-out forms, checking the `Origin` and `Sec-Fetch-Site` Chromium sends, including from
  pages forced to `no-referrer` (Chromium's `Origin: null`). The demo servers are started with
  `timeout 120`.

Dashboard GETs project elapsed reviews as due. The resulting study frontier matches MCP after it
applies those reviews. The risk and load-bearing lists show up to 20 entries each and report their
full totals. The panels response provides every at-risk concept ID in `risk_ids` for the graph.
Prerequisites appear to the left, node size reflects transitive dependents, and labels identify
each rung and at-risk node. The browser test records a wrong answer for Fractions and checks
that both its direct and transitive dependents become marked without a reload.
[Screenshot after the simulated slip](media/concept-graph-slip.png)

The progress table groups recorded mastery gains and slips by study day in the store timezone.
Keystone has no persisted study-session IDs, and MCP `progress` reports current totals.
The page refreshes on change events and once a minute so newly due reviews appear.

Each panel's query disclosure shows the named read queries compiled from the query registry and
POSIX-shell commands for Relate 1.6. The commands use the panel snapshot's time and elapsed-due
IDs, and bind selected concept IDs as JSON parameters. For a different student store, replace
`samples/algebra.rl` with the path to a copy of that store. If a writer holds the original file,
close it first. The disclosure describes how each panel turns the source rows into its view,
including traversal, sorting, limits, grouping, and time calculations. Graph walks repeat
layer queries with the newly reached IDs as the next frontier. Replay against the same unchanged
store to match the displayed snapshot. The student-scoped panels response exposes a fixed
allowlist of read query texts.
