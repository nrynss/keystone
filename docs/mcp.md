# MCP server

The student studies in the AI chat they already use; the chat reaches Keystone over MCP
(`src/mcp/`, the official Rust SDK `rmcp`). This page is the contract: how the server runs, every
tool's input and output, and the error codes. To connect a particular client (Claude Code,
Codex, opencode, Claude Desktop, ChatGPT and others, local or hosted), see the
[client setup guide](clients.md).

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

For every student at once over streamable HTTP, see [Streamable HTTP](#streamable-http) below:

```sh
keystone serve --http [--data data] [--addr 127.0.0.1:7878] [--embedder none|hash|bge] \
               [--capacity 64] [--timezone UTC] [--max-sessions 1024]
```

### Process model

* **One process, one student** (under `--stdio`; `--http` serves many students from one process,
  below). A `.rl` file is locked whole by the process that writes it, so the
  dashboard cannot be a second process. `--stdio` runs the MCP server on stdin/stdout **and** the
  dashboard HTTP server on loopback in the same process, sharing one `StoreManager` and one
  `ChangeFeed`. A second server for the same student fails at startup (`cannot open student`),
  and a dashboard or `--http` server in another process gets `store_in_use` for that student
  ([the one-process rule](clients.md#the-one-process-rule)).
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
`add_concepts`, `add_questions`, `submit_answer` and `grade_free_text` take it; `get_question`,
`why`, `at_risk`, `progress` and `recall` only read and stay concurrent. `next_to_study` and
`due_for_review` apply due reviews, so they first check read-only (`mastery::list_due_for_review`)
and take the lock only when a review is due, re-checking under it (`apply_due_reviews` is
idempotent); with nothing due, a slow write does not delay them. A call takes its in-flight permit before the lock, so
`drain` at shutdown waits for queued writers and the lock holder never waits on `drain`. Students
never wait on each other. The background embedding sync does not take the lock, so its writes can
still overlap a tool's; every write path retries a conflict up to 5 times with a short jittered
exponential backoff (`graph::conflict_backoff`: 2 ms doubling per retry, plus up to as much again
in jitter).

The lock map is bounded (`WriterLocks::PRUNE_AT`, 1024): once it holds that many entries, adding
a new student first forgets every entry nobody holds or waits for. So it never holds more than
1024 idle entries plus one per running or queued writer (and every queued writer holds one of the
in-flight permits). A test drives 3 072 students through it and checks the bound and that a held
lock survives pruning.

### Time and ids

Tools use the wall clock (`time::now_utc`) for `answered_at`, review checks and so on. The clock
is injected (`mcp::Clock`, `Arc<dyn Fn() -> String>`), so tests run on fixed or stepped times.
The server makes answer, mastery-change and (when omitted) question ids as `{kind}-{prefix}-{n}`,
where the prefix is the process start time in base 36: unique across restarts and within a run.

### Embeddings

The default is `--embedder none`: no model is loaded and nothing is downloaded; new stores get the
default (BGE) embedding contract and concepts stay unembedded until a process with `bge` syncs
them. `recall` still works then, as **keyword plus graph**: the vector half of its search is
skipped and it says so (`search: "keyword"` and a `note`). With `bge` or `hash` it is hybrid
(`search: "hybrid"`) once the embedder is ready; while `bge` is still loading at startup, recall
is keyword plus graph and its note says the model is loading.

* `--embedder bge` (`BAAI/bge-small-en-v1.5` through fastembed): the weights (about 128 MB) are
  downloaded **on first use**, into `HF_HOME` if set (fastembed prefers it), else
  `FASTEMBED_CACHE_DIR`, else `.fastembed_cache` in the working directory. The model is loaded by the background sync task at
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

**Failed syncs are retried.** A background sync that fails (a vector write that lost all five
conflict retries, a model error) or that skipped concepts renamed between its read and its write
leaves those concepts stale: their `embedding_text` no longer matches their text. The student goes
on a retry list, and a later tick of the sync task (`SyncOptions::retry_every`, 30 s after the
failure) syncs them again with no request needed; `sync_embeddings` finds exactly the concepts
whose `embedding_text` differs from `concept_text` or that have no vector, so a retry embeds only
what is stale. It is bounded and cheap: only students whose last sync failed are retried, each at
most once per tick, a retry reads one row per concept (no vectors), and after
`SyncOptions::max_retries` (5) failed retries in a row the student is dropped from the list
(logged) until its next request; `max_retries` 0 means a failed sync is never retried. A success
clears it. Until the retry lands, recall still finds a stale concept by its new words (keyword
half).

**A sync never creates a store.** The sync task opens a student's store with
`StoreManager::existing_store`: a student with no store file (never created, or deleted or moved
since the request) has nothing to sync and leaves the retry list, so neither a request nor a timer
retry can recreate an empty store.

**The embedder is shared with recall.** `Syncer::embedder()` hands the read tools the sync task's
embedder once it is ready, so `recall` embeds its search text with the same model (one short
text, about 24 ms with bge, on the tool's blocking thread; the model's mutex may make it wait for
a sync batch in progress). If that embedder is another model than the one a student's guide
was embedded with, recall does not use it for that guide: it is keyword plus graph, with a
`note` saying so.

## Streamable HTTP

`keystone serve --http` (`src/serve.rs`, `src/mcp/http.rs`) serves MCP over `rmcp`'s
streamable-HTTP transport for **every student**, and the dashboard, in one process on one loopback
port. Both share one `StoreManager`, one `ChangeFeed` and one `Tools`, so the per-student writer
lock serialises one student's writes across every HTTP session (and tool links point at the same
port). The log line at startup gives the address:
`MCP on http://127.0.0.1:7878/students/{student}/mcp, dashboard on http://127.0.0.1:7878/`.

### One URL per student

```
http://127.0.0.1:7878/students/{student}/mcp[?tz=Asia/Kolkata]
```

The student is in the **URL path**, read from each request (`rmcp` hands the tool handler the
request's `Parts`; the router has already put a `StudentRoute` in its extensions). A path rather
than a header because a Claude Desktop custom connector is configured with a URL only and cannot
set headers; a path also keeps the student visible in every client config and log line. Each
session is pinned to the student of its first tool call: the same `Mcp-Session-Id` sent to
another student's URL gets an `invalid_input` tool error (`this MCP session belongs to another
student`), and nothing is created for that student. (In public mode a session is bound to its
account at `initialize` instead, and every verb is checked; see *Hosted*.) The pin is set before the call runs, so a
first call that fails (a bad argument, say) still pins the session to its student.

**Every new student URL creates a store.** There is no sign-in: the first tool call through
`/students/{anything}/mcp` creates that student's `.rl` file (about 40 KB empty; a probe of 2,500
students wrote 107 MB). This is why the server is loopback-only; anything that exposes it must
authenticate and decide who may create students: that is public mode, below.

### Identity to store id

`{student}` is a percent-decoded identity, mapped deterministically to a store id
(`mcp::http::store_id`):

0. The identity is NFC-normalised first. A name with an accent can arrive composed (`Zoë` as
   U+00EB) or decomposed (`e` plus U+0308, as macOS file names and some keyboards produce); they
   look the same to the student, so they are one student. Nothing else is folded: identities are
   **case-sensitive** (`Ann` and `ann` are two students, see step 4), and compatibility forms
   (NFKC: full-width letters, ligatures) are not merged, since those are visibly different.
1. The identity must be 1 to 128 characters with no control character, else HTTP 400
   `bad_student_id` (so is a segment that is not UTF-8).
2. Its slug: ASCII letters lowercased; digits, `-`, `_` kept; each run of other characters one
   `-`; leading `-`/`_` and trailing `-` trimmed.
3. If the slug equals the identity, the identity is a valid store id
   (`store::validate_student_id`: `a-z 0-9 - _`, 1 to 64, starts with a letter or digit, not a
   Windows device name), and it does not end in `-` plus 16 lowercase hex digits, the id is the
   identity itself: `ann` is `ann.rl`, the same file `--stdio --student ann` uses.
4. Otherwise (the slug changed it, or it is invalid, reserved or hash-shaped) the id is the slug
   cut to 47 characters, `-`, and the first 16 hex digits (64 bits) of the SHA-256 of the
   (NFC) identity: `Bob Smith` is `bob-smith-<hash>`, `Ann` is `ann-<hash>` (not `ann`), `con` is
   `con-<hash>`, `日本` is `h-<hash>`.

The raw identity never names a file unless it already is a safe id. Distinct identities never
share an id short of a 64-bit hash collision: step-3 ids never end in `-` and 16 hex digits,
step-4 ids always do, and two step-4 ids match only if their hashes do. (A stdio student whose id
happens to end in `-` and 16 hex digits maps to a hashed id over HTTP; use its own store id only
through `--stdio`.)

### Time zones

`StoreManager` creates stores with one `StoreConfig`; a store created through
`StoreManager::store_in_zone` gets the zone it is given instead. Over HTTP the zone comes from the
`tz` query parameter (a URL is all a connector takes), else the server's `--timezone` (default
`UTC`). Both are checked with `schema::check_timezone`, **exactly the check store creation
makes**: jiff must know the zone and so must Relate (its `datetime({timezone})`, run on a
process-wide `:memory:` database, so nothing touches the disk). That means the exact case and
Relate's zone set: `Asia/Kolkata` is fine, `asia/kolkata`, `posixrules` and `Factory` (which jiff
alone accepts) are refused. A bad `tz` is HTTP 400 `bad_timezone` before anything is created; a
bad `--timezone` stops startup.

`tz` must be 1 to 64 characters of `A-Z a-z 0-9 / _ + -`. The query is parsed by hand: a literal
`+` stays a plus (`?tz=Etc/GMT+5` works, as does `%2B`; no zone name has a space), `%XX` is
decoded, and any other parameter, a repeated `tz` or a bad escape is 400 `bad_query`.

The zone only matters **when it creates the store** (first contact): an existing store keeps its
own zone, and a later URL naming another zone changes nothing. When several sessions' first calls
race with different zones, one of them creates the store and its zone is the one stored (a test
races four). Nothing is created by the handshake; the first tool call creates the store.

**Creation is all or nothing.** If creating a store fails part-way (`schema::open` refuses
something after Relate has begun the file), `StoreManager` removes the file (and anything named
after it) before releasing the slot, so no half-made store is left for the dashboard or a later
call to finish with other settings.

### Security

* **Loopback only.** `--addr` must be `127.0.0.1` or `[::1]` (any port); anything else is refused
  at startup, with no flag to override it, as there is no sign-in. Other loopback addresses such
  as `127.0.0.2` are refused too, because the `Host` allowlist below would then refuse every
  request (the same check, `dashboard::check_listen_addr`, applies to `keystone serve` and to the
  dashboard under `--stdio`). Expose it to another machine only behind something that
  authenticates; that is not part of T3.2.
* **`Host`**: the dashboard's allowlist (`dashboard::host_allowed`): exactly one `Host` naming
  `localhost`, `127.0.0.1` or `[::1]` with an optional valid port, else 403 `forbidden_host`
  (DNS rebinding).
* **`Origin`** (the MCP spec requires checking it): a request without `Origin` passes (every
  non-browser client, Claude Code included); one with `Origin` must be this server's own origin,
  `http://` plus a loopback name and exactly the listening port, else 403 `forbidden_origin`
  (`null`, `https`, other hosts, other ports and duplicates are refused). So a web page on any
  other origin, another local dev server included, cannot drive the tools from a browser.
* Both checks run in our router before `rmcp` sees the request; `rmcp`'s own `Host` and `Origin`
  checks stay on behind them. Responses carry `nosniff`, `no-referrer` and `no-store`.
* **No answer keys in responses or default logs**, as under stdio: the same tools, and the same
  `rmcp=info` cap on the log filter (a test runs the binary and scans its stderr).

### Sessions

`rmcp`'s in-memory session manager wrapped in `mcp::http::BoundedSessions`:

* **A hard cap.** At most `--max-sessions` (default 1024, at least 1; `0` is refused) sessions. A
  place is reserved atomically before `rmcp` creates a session and released when the session
  closes: by the client's `DELETE`, or when its worker ends (idle expiry, a failed handshake,
  shutdown), or when creating it fails. A new session past the cap gets 503 `too_many_sessions`
  with `Retry-After: 30` (a test fires 120 `initialize`s at once against a cap of 10).
* **Idle expiry.** A session with no traffic for 30 minutes is closed (`rmcp`'s keep-alive); the
  client starts a new one, as the spec requires on a 404.
* Only `initialize` creates a session. The stateless path that 2026-07-28 clients use (no
  `initialize`, no `Mcp-Session-Id`) holds no session and is **not counted** against the cap;
  while the cap is full those requests are refused with 503 too, because they cannot be told from
  an `initialize` before the body is read. Each such request lives only as long as its call.

### Shutdown

SIGTERM or Ctrl-C: new tool calls are refused (`shutting_down`) and running ones finish their
store work (`Tools::drain`), then the server waits for every POST response under way to be
written (so those results reach their clients), ends every MCP session and the dashboard's SSE
streams, stops the HTTP server, stops the background sync, and `StoreManager::shutdown`
checkpoints every open store and releases its lock. Each stage waits at most 10 s. New HTTP
requests during shutdown get 503 `shutting_down`.

Only a POST whose body has been read counts as a response under way: the router reads the body
(at most 4 MiB, else 413 `too_large`) before taking its place, and the read races shutdown, so a
client that never finishes its upload gets 503 `shutting_down` at once and cannot hold shutdown
up. Open GET event streams end when the sessions do. A test holds one of each open and shutdown
takes well under 3 s.

### Client config

Claude Code:

```sh
claude mcp add --transport http keystone http://127.0.0.1:7878/students/ann/mcp
# or, with a zone for a new student:
claude mcp add --transport http keystone "http://127.0.0.1:7878/students/ann/mcp?tz=Asia/Kolkata"
```

or in `.mcp.json`:

```json
{ "mcpServers": { "keystone": {
    "type": "http", "url": "http://127.0.0.1:7878/students/ann/mcp?tz=Asia/Kolkata" } } }
```

Claude Desktop: not through a custom connector. Claude's remote connectors connect from
Anthropic's cloud, not from your machine, so they cannot reach a loopback URL; use the stdio
config above (one student per process). Other clients, and the hosted server's connectors, are
in the [client setup guide](clients.md).

### HTTP errors

Refusals before MCP are JSON `{"code", "error"}`: 400 `bad_student_id`, `bad_timezone`,
`bad_query`, `bad_body`; 403 `forbidden_host`, `forbidden_origin`; 413 `too_large`; 503
`too_many_sessions`, `shutting_down`.
Everything after that is MCP, with the tool error codes below.

## Hosted: public mode

`keystone serve --http --public-host keystone.nryn.dev` (`src/mcp/auth/`, `src/serve.rs`) serves
the same tools to students on the internet, behind a TLS-terminating proxy (Traefik and
Cloudflare for keystone.nryn.dev). It is **off by default**; without `--public-host` everything
above is unchanged (loopback only, one URL per student, no sign-in).

Keystone is both the MCP **protected resource** and its **authorization server**, following the
MCP authorization spec (revision 2026-07-28) and OAuth 2.1. Students sign in with **GitHub** or
with a **one-time code emailed** to them through Resend (*Email sign-in* below); either way
Keystone issues its own tokens. `rmcp`'s `auth` feature is
client-side only (discovery, registration, PKCE and refresh for MCP *clients*), so the server
side is a small axum layer; the tests drive it with `rmcp`'s own OAuth client
(`AuthorizationManager`), which checks it from the other side. The GitHub leg uses the `oauth2`
crate over `reqwest`.

### Endpoints

| Path | What |
|---|---|
| `POST /mcp` (and `GET`, `DELETE`) | MCP, bearer token required. The student comes from the token. `?tz=` as in loopback mode |
| `/students/{identity}/mcp` | 404 `not_found` in public mode: the student is never chosen by the URL |
| `GET /.well-known/oauth-protected-resource/mcp` | Protected Resource Metadata (RFC 9728) for `https://HOST/mcp`. Also at `/.well-known/oauth-protected-resource` (for the origin as the resource; a token asked for with either is bound to `/mcp`) |
| `GET /.well-known/oauth-authorization-server` | Authorization Server Metadata (RFC 8414). Issuer `https://HOST` |
| `POST /oauth/register` | Dynamic Client Registration (RFC 7591): public clients only (`token_endpoint_auth_method` `none`), ids `kc_…`. At most 4 KiB, 20 `redirect_uris` of at most 1024 bytes (Gemini registers more than five), a `client_name` of at most 64 characters with no control, zero-width or bidi characters |
| `GET /oauth/authorize` | Authorization request: `response_type=code`, PKCE `S256`, `state` and `resource` (RFC 8707) all required, `scope` (`keystone`, `offline_access`). Other methods (HEAD included) are 405 and start nothing |
| `GET /oauth/github/callback` | GitHub's redirect back (register this as the GitHub OAuth app's callback). 404 when GitHub sign-in is off |
| `POST /auth/github` | The sign-in choice page's *Continue with GitHub* (flow cookie, CSRF token, `Origin` checked) |
| `POST /auth/email` | The choice page's *Email me a code*: form fields `csrf`, `email`. Shows the code page |
| `POST /auth/email/verify` | The code page: form fields `csrf`, `code`. Goes on to the consent page (MCP) or the dashboard |
| `POST /oauth/consent` | The consent page's answer (CSRF token, `Origin` checked) |
| `POST /oauth/token` | `authorization_code` (with `code_verifier`, `redirect_uri`, `resource`) and `refresh_token`. Form body only |
| `POST /oauth/revoke` | Token revocation (RFC 7009): revokes the whole grant. Always 200 |
| `GET /auth/login?next=/path` | Dashboard sign-in (same flow, GitHub or email, no consent page). Other methods are 405 |
| `GET /auth/me` | `{student, name, login, csrf}` for the dashboard session, else 401, plus `"operator": true` only when the viewer is the configured operator (absent for everyone else, so a non-operator's answer is exactly the pre-feature shape). `name` is the person's name to show them (#74): the sanitised GitHub profile name (refreshed at each sign-in; the login when none is stored), the address for an email account |
| `GET /auth/config` | `{github, email}`: which sign-in methods this server has configured (from the same settings the sign-in choice uses), so the public pages claim only methods that are on (#74). Signed-out, no-store, behind the public `Host` check like `/auth/me`; absent in loopback mode |
| `GET`/`POST /auth/logout` | Sign out (the POST needs the CSRF token and our `Origin`) |
| `GET /healthz` | `{"status":"ok","commit":"<git sha>"}`; the commit is `KEYSTONE_COMMIT` at build time, else `git rev-parse HEAD`, else `unknown` |
| `/`, `/students/{id}`, `/api/…` | The dashboard, for the signed-in student's own data only (`docs/dashboard.md`). `/` is the landing page for everyone, signed in or out (#74); a GET of `/students/{id}` without a session is redirected to sign in; any other unknown path, `/.well-known/…` included, is a plain 404 |
| `/operator` | The all-students list, for the configured operator alone (#74, only in public mode); nothing links here. Indistinguishable from an unknown path at the HTTP layer for anyone else: signed-out it is the same JSON 404 as a signed-out unknown path; signed-in it is the same SPA shell fallthrough as a signed-in unknown path (the page then renders the generic 404 view, told apart client-side by `/auth/me`'s operator-only field, and `/api/students` still lists only their own id). With no operator configured, signed-in is likewise just the shell. In loopback mode it serves the same list as `/` (loopback trust, no sign-in) |

A request to `/mcp` without a token gets 401 with
`WWW-Authenticate: Bearer resource_metadata="https://HOST/.well-known/oauth-protected-resource/mcp", scope="keystone"`;
an unknown, expired, revoked or wrong-audience token adds `error="invalid_token"`; a malformed
header is 400 `invalid_request`. Tokens are accepted in the `Authorization` header only, never in
the query string.

### The MCP sign-in flow

1. The client gets the 401, reads the resource metadata, then the authorization server metadata.
2. It registers (DCR), or uses a Client ID Metadata Document URL as its `client_id` (below).
3. It sends the student's browser to `/oauth/authorize` with a PKCE `S256` challenge, `state` and
   `resource=https://HOST/mcp`, all three **required** (claude.ai and `rmcp` send them; without
   `state` the error goes back with no `state`, without `resource` it is `invalid_target`).
   Keystone checks the client and the **exact** `redirect_uri` (a
   registered `http://localhost`/`127.0.0.1`/`[::1]` redirect matches on any port, as RFC 8252
   says for native apps; nothing else is relaxed: no prefix, trailing-slash or case folding).
   A bad client or redirect shows an error page and never redirects; other errors go back to the
   client with `error`, `state` and `iss`.
4. Keystone keeps the request in a short-lived server-side flow keyed by a random
   `__Host-keystone-flow` cookie, and sends the browser to GitHub with its own `state` and PKCE.
   When email sign-in is configured it shows a **choice page** instead (*Continue with GitHub*,
   or an address and *Email me a code*); the email leg is described under *Email sign-in*, and
   rejoins this flow at step 6. With GitHub alone, the browser goes straight to GitHub as before.
   A flow that has not come back from GitHub lasts 5 minutes; once it has, the consent page has
   10. The flow table is bounded (*Abuse limits* below).
5. GitHub sends the browser back to `/oauth/github/callback`. Keystone checks the `state`
   against the flow cookie (constant time; a callback in another browser is refused, so nobody
   can sign a victim in as themselves), redeems GitHub's code, reads `GET /user` and drops the
   GitHub token. No GitHub scope is requested: only the public profile is read. With an
   allowlist (below), an account not on it gets a 403 page saying the server is invitation-only,
   and nothing (no account, no store, no session) is created. Reloading the callback after this
   step (a replayed `code`) shows the same consent page again and never deletes the flow; a
   second exchange running at once gets 409.
6. A **consent page** names the client (a registered client's name is marked "unverified,
   self-declared", since any app can register under any name; control, zero-width and bidi
   characters are refused in names at registration), the full origin it will send the student
   back to (scheme, host and any non-default port, with a warning for a loopback
   redirect), the GitHub login and the store id, and asks for a time zone
   (filled in from the browser). The spec requires consent here, because Keystone proxies one
   static GitHub app for many dynamically registered clients; without it a malicious client
   could ride an earlier GitHub approval.
7. Allow: a code (60 s, single use) goes to the client's `redirect_uri` with `state` and `iss`
   (RFC 9207). Deny: `access_denied`. The flow is taken out of the table atomically, so two
   answers at once (a double click) issue one code; the other gets 409. The answer is never a
   redirect but a small page with a link and a `Refresh: 0` header. Chromium applies the
   consent page's `form-action` to every hop of a form's redirect chain, and some clients'
   callbacks redirect on to an origin nobody can name in advance. Gemini's
   (`oauth-redirect.googleusercontent.com`) does, and with a 302 its *Allow* did nothing.
   The consent page's `form-action` is therefore just `'self'`.
8. The client redeems the code at `/oauth/token` with the PKCE verifier, the same `redirect_uri`
   and `client_id`, and `resource`. It gets an access token (1 hour) and a refresh token.

### Email sign-in

Email sign-in (`src/mcp/auth/email.rs`) is a second upstream next to GitHub, plugged into the
same flow: the same `__Host-keystone-flow` cookie and server-side flow, the same CSRF token and
`Origin` check on every form, the same per-account limit, consent page and token issuance. Only
the leg between "who are you" and "here is who you are" differs.

1. The choice page takes an address and posts it to `/auth/email`. The address is
   **normalised**: trimmed, Unicode NFC, the domain part lower-cased; the email goes to this
   form, local part as typed. For the account id, the allowlist and the per-address send limit
   it is then compared **wholly lower-cased** (below). Refused on the page: anything that is not
   one `local@domain`; spaces, controls, Unicode format characters (category Cf: zero-width
   characters, bidi overrides and marks, tags) and address-list punctuation anywhere; and a
   domain that is not ASCII labels of letters, digits and inner hyphens (at least two labels,
   each at most 63). An **international domain** is refused with a message asking for its
   ASCII `xn--` form rather than converted (no IDNA library is pulled in for it, and the `xn--`
   form reaches the same mailbox). A non-ASCII local part is accepted.
2. Keystone makes a **6-digit code** (uniform, from the OS random source), stores its hash as
   this flow's pending code, and has Resend email it (`POST https://api.resend.com/emails` with `from`, `to`, `subject`, `text`
   and `html`). The email is plain text plus a minimal HTML part: the code, that it expires in 10
   minutes and works once, and "if you did not ask for this code, ignore it". No links (nothing
   in it signs anyone in by itself), no images, no tracking.
3. The code page posts the code to `/auth/email/verify`. A correct code signs the student in,
   and the flow continues exactly as after GitHub: the consent page for MCP, a session for the
   dashboard.

**Codes**: 10 minutes, single use, at most **5 attempts** (the fifth wrong one burns the code,
and a sixth attempt is refused even with the right code). A pending code belongs to **one sign-in
flow**: it is keyed by a hash of the flow's cookie and carries the `em-` account it signs in
to. Asking again in the same flow replaces that flow's code (and starts its attempts again);
two flows for the same address (the student, and someone who typed their address) each have
their own code, and verifying reads and counts attempts on **this flow's row only**, so nobody
can replace, guess at or burn another browser's code. Only a hash is stored, in `auth.rl`:
SHA-256 over a label, **the flow's cookie** and the code. So a copy of the auth store cannot be
brute-forced over the million possible codes (the cookie is 256 random bits and is never
stored), and a code only works in the browser that asked for it. The stored and computed hashes
are compared in constant time (`subtle`). A flow may ask for at most 3 codes
(`email_sends_per_flow`); code entries are also rate limited per flow and per client address.

**Not revealing who has an account, or who is allowed.** `/auth/email` answers every well-formed
address with the same page ("if this address may sign in here, a code is on its way"), whether
the address has an account, has none, is not on the allowlist, or has used up its own send
limit. **Every accepted request writes the flow's pending-code row**; only an allowed address
under its send limit also gets an email, and for any other the row holds a random hash that no
code can match. So `/auth/email/verify` behaves identically too: every wrong, expired, used-up
or burned code (and every code for an address that got no email) gets the **same refusal**
("that code is not right, has expired or has been used up...") and costs the same attempt, and
the fifth burns the row either way. The email is sent in a background task, so the response
never waits for Resend, and every path makes the same one auth-store write, so the timing
differs only by spawning that task. Sign-up is open by default, so a new address and a known
one are treated exactly alike; the account record is written only when a code is verified, and
the pending row never holds the address.

**What can still be abused.** Anyone can type a student's address and so **spend that
address's send budget** (`email_sends_per_address`, 5 an hour): the student then gets no email
until the budget refills (they get the usual page, so nobody learns why). The per-client-address
limit (`email_sends_per_ip`) and the daily cap bound how much of this one source can do. With
open sign-up, anyone can likewise use up the **server-wide daily cap** (`email_sends_per_day`)
by asking for codes for many addresses from many client addresses, which stops email sign-in
for everyone until the next UTC day (GitHub sign-in still works); raise the cap with the Resend
plan, or use an allowlist, if that matters. A send that Resend refuses or that fails in transit
**still counts** against the daily cap (and the address's budget): the count is taken before
the background send, which is not retried.

**Configuration.** Email sign-in is **on only when both** an API key (`KEYSTONE_RESEND_API_KEY`,
or a file named by `KEYSTONE_RESEND_API_KEY_FILE`) **and** `--email-from` (such as
`Keystone <sign-in@send.nryn.dev>`) are set; one without the other is a startup error. Neither is
in the repository. Public mode needs at least one sign-in method (GitHub or email); with email
alone the choice page has only the email form, and the GitHub routes are 404.

**Owner setup, not done by Keystone or an agent:** the sending domain (`send.nryn.dev` in the
example) must be **verified in Resend**, which means adding the DNS records Resend lists (SPF,
DKIM and, recommended, DMARC) in **Cloudflare DNS** for nryn.dev, and creating a sending-only
API key. Until the domain is verified, Resend refuses the sends (they are logged as "email
sign-in code not sent", and the student never gets a code).

### Identity, stores and time zones

The identity is GitHub's **numeric user id**, which never changes (a login can be renamed and
then claimed by someone else). The store id is `gh-<id>`, so the GitHub user `ann` with id 1001
studies in `gh-1001.rl`. The login is shown on pages but never used to find a store.

An email account's store id is **`em-<hash>`**: `em-` and the first 32 hex digits (128 bits) of
the SHA-256 of the normalised address **wholly lower-cased**, so `ann@school.edu` studies in
`em-` followed by 32 hex digits `.rl`. It meets the same store id rules as `gh-<id>` (lower-case
letters, digits and `-`, at most 64 characters). `Ann@school.edu`, `ann@School.EDU` and
`aNN@school.edu` are **one account** with one send budget. This deviates from the spec's
"lower-case the domain part" in the safe direction: SMTP lets a server treat the local part's
case as significant, but almost none do, and keeping it would let one mailbox hold many
accounts and many send budgets. `+tags` are **not** stripped (`ann+maths@school.edu` is its own
account), since what a tag means is up to each mail provider. The email itself goes to the
address as typed.

**GitHub and email accounts are not linked.** A student who signs in with GitHub once and by
email another time is **two separate students** with two study records, even if the GitHub
account uses that same address: Keystone never reads the GitHub account's email, and has no way
to merge records.

**What is stored, and why.** For a GitHub account: the numeric id, the latest login, the
sanitised profile `name` GitHub reports (control, bidi and zero-width characters stripped,
capped in length; refused never, since it is the person's own name — when nothing usable
remains, the login stands in), and first and last sign-in. Login and name are labels only,
refreshed at every sign-in and never used to find a store; the name is shown to the person
themselves (`/auth/me`'s `name`, the dashboard heading). For an email account: the **normalised address** (on the account, also shown as
its label on pages and in `/auth/me`), and first and last sign-in. The address is kept so that a
deletion confirmation can be sent to it (T7.4); it is not used for anything else, and no
mailing is ever sent. An address that asks for a code but never completes a sign-in is **not
stored**: a pending code is keyed by a hash of its flow's cookie and holds only the `em-` id,
the code's hash, its expiry and its attempt count, and is deleted when used, burned or expired
(the cleanup removes expired ones). Resend, as the
sender, also sees each address a code goes to. The privacy note (T7.4) repeats this.

`gh-<digits>` is also a valid loopback identity, so a loopback student named `gh-1001` would
study in the same file as GitHub user 1001. This is documented rather than refused: loopback mode
has no sign-in and already gives whoever reaches it every store in the data directory, the two
modes cannot have the same store open at once (a `.rl` is locked whole), and refusing the name
in loopback mode would break nothing but would not protect anything either. An operator who
moves a data directory between modes should not name loopback students `gh-<digits>`.

A new store's time zone is the one chosen on the consent page, stored with the grant; a `?tz=` on
`/mcp` wins over it; else the server's `--timezone`. Both go through the T3.2 zone check. As in
loopback mode the zone matters only when the store is created, on the first tool call.

### Tokens and their storage

| Thing | Lifetime | Notes |
|---|---|---|
| Authorization code | 60 s | Single use. A second redemption is refused **and revokes everything the first produced** (RFC 9700). Any failed redemption burns the code |
| Access token | 1 hour | Opaque (`ksa_…`), bound to the resource `https://HOST/mcp` and the client |
| Refresh token | 30 days, rotated on every use | `ksr_…`. Using an old one again revokes the whole family (every token of that grant) |
| Grant (a sign-in) | 90 days at most | Refreshing cannot extend a family past this; then the student signs in again |
| Dashboard session | 7 days | `__Host-keystone-session` cookie: `HttpOnly; Secure; SameSite=Lax; Path=/` |
| Sign-in flow | 5 minutes until GitHub's callback (or a code is sent), then 10 for the code or the consent page | In memory only (lost on restart: the student starts again) |
| Emailed sign-in code | 10 minutes | 6 digits, single use, 5 attempts; only a hash bound to the flow's cookie is stored. A new code replaces the old one |
| Registered client | Kept while it holds a grant; one with no grant is removed an hour after registering, or sooner when the unused-client cap evicts it | claude.ai registers a new client per connection |

Tokens are 256 random bits. **Only SHA-256 hashes** of codes, tokens and session cookies are
stored, so a copy of the auth store holds nothing usable; secrets are compared in constant time
(`subtle`) after the lookup.

**Refresh grace window.** A rotated refresh token presented again **within 10 s** of its
rotation, by the same client, while its family is live, rotates once more instead of counting as
reuse (at most 3 times). That covers a lost response and two refreshes racing from one client
(a test fires three at once; all succeed). Each such rotation is a branch of the same family.
After 10 s, or past 3, it is reuse and **revokes the whole family**, every branch included. The
window is short so a thief who replays a stolen token later is still caught.

The auth state lives in its own Relate store, `<data>/.auth/auth.rl` (`--auth-store PATH` to move
it), outside the student list, with its own named queries in `auth_queries/` (the same
conventions as `queries/`; times are integer Unix seconds). A background task removes expired
codes, tokens, families, sessions, unused clients and expired email codes every 10 minutes.
Accounts (`gh-<id>` with the GitHub id and latest login, or `em-<hash>` with the address, and
first and last sign-in) are kept.

### Hosts, origins and the proxy

* **Listen address**: any (`--addr 0.0.0.0:7878` in a container). Public mode does not apply the
  loopback-only rule.
* **`Host`** must be the public host (any port, since the proxy may pass one). The one exception
  is a loopback `Host` for `GET /healthz`, for the container's health check; every other path on
  a loopback or foreign `Host` is 403 `forbidden_host`.
* **`Origin`**, when present, must be `https://HOST` exactly, else 403 (`/mcp`, consent, the
  sign-in forms, logout). One exception, on the forms only: `Origin: null` passes when
  `Sec-Fetch-Site` is exactly `same-origin`. A browser sends `null` for a same-origin form POST
  from a page whose referrer policy is `no-referrer` (Chromium did, before the pages were
  `same-origin`), and a page cannot forge `Sec-Fetch-Site`. `null` with any other or no
  `Sec-Fetch-Site` is refused; `/mcp` refuses `null` always (nothing legitimate sends it there).
* **`Host`** must name a numeric port if it names one (`HOST:http` is 403).
* **`X-Forwarded-*` and `Forwarded` are ignored entirely.** The external URL is configuration
  (`https://` + `--public-host`), not something a request can claim, so a spoofed
  `X-Forwarded-Host` or `-Proto` cannot change issuer, audience, redirect or cookie decisions
  (a test sends them and checks the issuer and the host check). Cookies are always `Secure`
  (the proxy terminates TLS; the browser only ever sees https).
* **Client address**, for the per-address rate limits only. It must be **chosen explicitly**:
  public mode refuses to start without `--client-ip-header` (or `KEYSTONE_CLIENT_IP_HEADER`).
  Behind a proxy every connection comes from the proxy, so a default of "the TCP peer" would put
  every user in one budget: a few logins would lock everyone out of signing in, and one busy
  client would block every user's token refresh.
  * `--client-ip-header CF-Connecting-IP` behind Cloudflare (with Traefik behind it, as on
    keystone.nryn.dev). Cloudflare sets the header and overwrites any value a client sends.
  * `--client-ip-header none`: the TCP peer, for a server that clients reach **directly** (no
    proxy). It logs a warning at startup that the limits are per connection peer.

  **A header is only as trustworthy as the path to Keystone.** Anyone who can reach the origin
  without going through Cloudflare can put any address in `CF-Connecting-IP`, and so rotate
  through budgets at will. The origin must therefore be reachable **only through Cloudflare**:
  a Cloudflare Tunnel, a firewall that admits only Cloudflare's published IP ranges to Traefik,
  or authenticated origin pulls (mTLS from Cloudflare to Traefik). Only name a header that the
  proxy in front always sets and overwrites. One valid IP address in that header is used;
  anything else (missing, repeated, not an address) falls back to the peer. `Host`,
  `Authorization` and `Cookie` are refused as the header. An IPv6 address is keyed by its /64,
  and an IPv4-mapped one as IPv4.
* **Slow and idle clients.** Public mode runs its own `hyper` accept loop (loopback mode keeps
  `axum::serve`):
  * a connection with no request under way must send a byte within **20 s** (`read_timeout`),
    whether it is new or idle after a response; then hyper's 20 s header read timeout bounds the
    whole request head (slowloris);
  * POST bodies on the OAuth endpoints and `/mcp` must arrive within 20 s (408);
  * a request is under way from when its head is read until its response body ends, so a long
    tool call or an open event stream is never cut;
  * at most **4096 connections** at once (`max_connections`); past that, new ones wait in the
    kernel's listen backlog;
  * at shutdown, connections with nothing under way (including one half way through its head)
    close at once, and an OAuth body still arriving is abandoned (503), so a half-sent request
    cannot hold shutdown for its 10 s stage. `/mcp` bodies race shutdown as in loopback mode.
* **No CORS.** No endpoint sends `Access-Control-Allow-*`, so a web page cannot read Keystone's
  responses cross-origin. claude.ai runs registration, the token exchange and MCP from its
  servers, and Claude Code is not a browser, so nothing needs CORS; MCP clients that run in a
  browser are not supported.
* Pages carry a CSP with script and style hashes, `frame-ancestors 'none'` and a per-page
  `form-action`; every response is `no-store`, `nosniff`, `X-Frame-Options: DENY`. Pages are
  `Referrer-Policy: same-origin`, so their forms post with a real `Origin` (under `no-referrer`
  a browser sends `Origin: null`) and nothing leaks cross-site; JSON and redirects are
  `no-referrer`.

### Configuration

| Setting | Where |
|---|---|
| Public host | `--public-host keystone.nryn.dev` (needs `--http`) |
| GitHub OAuth app client id | `KEYSTONE_GITHUB_CLIENT_ID` |
| GitHub OAuth app secret | `KEYSTONE_GITHUB_CLIENT_SECRET`, or a file: `KEYSTONE_GITHUB_CLIENT_SECRET_FILE` or `--github-client-secret-file PATH` (for container secrets) |
| Resend API key (email sign-in) | `KEYSTONE_RESEND_API_KEY`, or a file: `KEYSTONE_RESEND_API_KEY_FILE` |
| Email sender | `--email-from 'Keystone <sign-in@send.nryn.dev>'` (a domain verified in Resend). Email sign-in is on only with both this and the key |
| Auth store | `--auth-store PATH` (default `<data>/.auth/auth.rl`) |
| Operator | `--operator gh-9533376` or `KEYSTONE_OPERATOR` (the flag wins; empty is unset). The one signed-in account whose `/auth/me` carries `operator: true`, who alone sees the list at `/operator` and every student from `/api/students` (#74); validated as a student id at start-up. Unset: nobody may, and `/operator` is indistinguishable from an unknown path at every level |
| CIMD prefixes | `--cimd-origin https://claude.ai/oauth/` (repeatable; a URL prefix ending in `/`, or a bare origin; default none) |
| Allowlist | `--allow-github-id ID`, `--allow-github-login LOGIN` (both repeatable), `--allow-github-file PATH` (one entry per line, `#` comments), or `KEYSTONE_ALLOW_GITHUB` (comma separated) and `KEYSTONE_ALLOW_GITHUB_FILE`. A number is an id; anything else a login. Email entries: `--allow-email ADDRESS` or `--allow-email @DOMAIN` (repeatable), or `KEYSTONE_ALLOW_EMAIL` (comma separated). Default: none, which means **open sign-up** |
| Client address source | **Required.** `--client-ip-header CF-Connecting-IP` behind Cloudflare, or `--client-ip-header none` (the TCP peer) when exposed directly; also `KEYSTONE_CLIENT_IP_HEADER` |
| Limits | `--limit NAME=VALUE` (repeatable) or `KEYSTONE_LIMITS=NAME=VALUE,...`; the flag wins. Names and defaults under *Abuse limits* |
| Commit in `/healthz` | `KEYSTONE_COMMIT` at **build** time (a container build has no `.git`) |

Public mode **refuses to start** unless at least one sign-in method is configured (both GitHub
values, or the Resend key and `--email-from`) and the client address source is chosen; half a
GitHub or email configuration is an error too, and so is an operator that is not a student id,
and any public-mode flag without
`--public-host`. Secrets are never logged. Nothing about the app or the key is in the repository.

The GitHub OAuth app (created by the operator, not by Keystone) needs the callback URL
`https://keystone.nryn.dev/oauth/github/callback`.

```sh
KEYSTONE_GITHUB_CLIENT_ID=... KEYSTONE_GITHUB_CLIENT_SECRET_FILE=/run/secrets/github \
  keystone serve --http --public-host keystone.nryn.dev --client-ip-header CF-Connecting-IP \
  --addr 0.0.0.0:7878 --data /data
```

**Hosting note (keystone.nryn.dev).** Cloudflare in front, Traefik behind it, Keystone behind
Traefik. Only Cloudflare may reach Traefik's public port (a tunnel, a firewall allowlist of
Cloudflare's IP ranges, or authenticated origin pulls), and Keystone's port is reachable only
from Traefik (a container network, not published). Without that, `CF-Connecting-IP` can be
forged and the per-address limits do not hold.

### Who may sign in

**Without an allowlist, sign-up is open:** anyone with a GitHub account or an email address can
sign in and get a store (as decided for launch, #31), and the server logs a warning at startup
saying so. With one, only the listed accounts get in: GitHub ids and logins, email addresses
(`--allow-email ann@school.edu`, normalised as at sign-in and compared wholly lower-cased, like
the account id) and email domains (`--allow-email @school.edu`: any address at
exactly that domain, not its subdomains). The list is one list: a server that lists only email
entries admits no GitHub account, and the other way round. A GitHub account not on it sees the
invitation-only page after GitHub, and nothing is created for it. An address not on it gets the
same "check your email" page as anyone else but no email (so the page does not reveal the
list), and no code works for it. Prefer ids (`gh api users/LOGIN --jq .id`): a login can be renamed and then claimed by
someone else, an id never changes. The list is read at startup, so **a change takes effect on
restart**. After a restart without an entry, that account is locked out: its tokens and
sessions are refused (401 / sign in again), and nothing of its is deleted.

Under open sign-up, what one account can hold is capped (*Abuse limits*): at most 20 live
grants, 8 MCP sessions and 10 dashboard sessions (a new one ends the oldest), 10 sign-ins at
once then 1 every 2 minutes, and 20 new MCP sessions at once then 1 every 3 seconds. Per-store and global size caps are T7.2 (#30); until then an open server can be
filled by sign-ups from many GitHub accounts.

### Abuse limits

Everything an anonymous client can make Keystone hold is bounded, per client address (above)
where it can be, and per account once GitHub has said who it is. Each has a `--limit` name;
rates are written `BURST/PERIOD` (`10/6s`: ten at once, then one every 6 s). Values are brought
within range rather than refused when extreme: durations (periods, `read_timeout`) between
1 ms and an hour, `unused_client_s` at most 30 days, `max_connections` at most 65 536.

| What | `--limit` name | Default |
|---|---|---|
| Sign-in starts (`/oauth/authorize`, `/auth/login`), per address | `flows` | `10/6s` (429 `rate_limited` with `Retry-After`) |
| Flows in progress per address: a new one evicts **that address's** oldest, so a flood from one address never refuses another | `flows_per_client` | 5 |
| Flows in progress in all (the oldest goes) | `max_flows` | 10 000 |
| Registration (`/oauth/register`), per address | `register` | `20/6s` (429 `slow_down`) |
| Clients that hold no grant: a new registration past it evicts the oldest (logged). A client with a live grant is never evicted; one whose grant is revoked is unused again | `max_unused_clients` | 500 |
| An unused client is removed this long after registering | `unused_client_s` | 3600 |
| Token, revoke, callback, consent and the sign-in forms (`/auth/github`, `/auth/email`, `/auth/email/verify`), per address | `calls` | `60/1s` (429; `slow_down` on the OAuth endpoints) |
| Completed sign-ins per account (MCP and dashboard), checked after GitHub or a correct code | `account_signins` | `10/120s` (429 page with `Retry-After`; nothing is created) |
| Live grants per account: a new sign-in revokes the oldest grant and all its tokens. **claude.ai registers a new client, and so makes a new grant, for every new connection** (and Claude Code for every `/mcp` sign-in), so an account's 21st connection silently signs out its oldest one, which then has to sign in again | `grants_per_account` | 20 |
| Live MCP sessions per account: a new `initialize` closes the account's oldest session (its event stream ends and its place is freed), so one account cannot fill the server-wide `--max-sessions` cap | `mcp_sessions_per_account` | 8 |
| Authenticated MCP HTTP requests and dashboard API requests share one account budget | `account_requests` | `120/500ms` (429 `rate_limited` with `Retry-After`) |
| Time to send the initialized notification after opening an MCP session | `mcp_initialize_timeout` | `15s`; an unfinished session is closed |
| Student stores, server-wide | `max_stores` | 10 000 |
| Logical graph bytes per store | `store_bytes` | 64 MiB |
| Concepts, questions, answers per store | `store_concepts`, `store_questions`, `store_answers` | 10 000, 50 000, 100 000 |
| New MCP sessions (`initialize`) per account | `mcp_inits` | `20/3s` (429 `rate_limited` with `Retry-After`) |
| Dashboard sessions per account: a new one ends the oldest (and its event streams) | `sessions_per_account` | 10 |
| Dashboard event streams per account | `streams_per_account` | 4 (429 `too_many_streams`) |
| Sign-in codes emailed to one address (compared lower-cased). A request past it gets the same page as any other and sends nothing, so the limit reveals nothing about the address. Anyone can spend an address's budget (*What can still be abused*, above) | `email_sends_per_address` | `5/12m` (5 an hour) |
| Sign-in codes asked for in one sign-in flow; past it, a 429 page asks to start again | `email_sends_per_flow` | 3 |
| Sign-in codes requested per client address | `email_sends_per_ip` | `10/6m` (10 an hour; 429 page with `Retry-After`) |
| Sign-in codes emailed per UTC day, server-wide (protects the sending domain's reputation; Resend's free plan sends 100 a day). Counted in memory: a restart starts the day's count again | `email_sends_per_day` | 100 (503 page, for every address alike, so it does not reveal the allowlist). A failed send still counts; with open sign-up anyone can use it up |
| Code entries per client address | `email_checks` | `30/2s` (429 page) |
| Code entries per sign-in flow | `email_checks_per_flow` | `10/30s` (429 page) |
| Wrong guesses one emailed code survives (the last burns it) | `email_code_attempts` | 5 |
| First byte, request head, request body | `read_timeout` | `20s` |
| Open connections | `max_connections` | 4096 (at most 65 536) |
| OAuth request bodies | (fixed) | 16 KiB (413); a registration 4 KiB |
| CIMD fetches | (fixed) | single flight per URL, at most 8 at once; cached per `max-age` between 60 s and an hour; a failed fetch is cached for 30 s; the cache (256) forgets its least recently used entry |

Embedders using `McpHttp::public` directly must construct it before opening any student store or queueing background sync. Its constructor configures the shared manager and tools from `Limits`, and returns an error if a store was already opened or conflicting limits were configured. Repeating the same configuration is supported.

The storage limits apply in public mode. The byte limit is Relate’s logical graph and index size, including background embedding writes; it is not a physical disk, database file, or WAL size limit. Existing stores remain accessible at the store count limit. Growing writes beyond a quota are refused with `quota_exceeded`. The request budget covers all authenticated MCP verbs and dashboard API requests, including event stream openings; static assets and sign-in endpoints have their own controls. Clients receiving 429 should wait for `Retry-After` and retry, including during MCP initialization.

**claude.ai users share a budget.** claude.ai makes registration, token and revocation calls
from Anthropic's servers, which use a handful of addresses, so `register` and `calls` are in
effect shared by **every claude.ai user of this server** (sign-in starts and the GitHub callback
come from each student's own browser, so those stay per student). The defaults allow about 10
registrations a minute and 1 token call a second after a burst, plenty for a class; a server
with many claude.ai users should raise them (`--limit register=60/1s --limit calls=600/100ms`)
rather than wait for 429s. The cap on unused clients, not the rate, is what bounds the store.

The rate limiters keep at most 100 000 keys each. Past that they first forget keys whose bucket
has refilled (nothing is lost: they would start full), then the least recently used tenth; they
never forget everyone at once, so rotating through addresses cannot reset a busy client's
budget.

### MCP sessions in public mode

An MCP session is **bound to its account** when `initialize` creates it. An account holds at
most 8 live sessions (`mcp_sessions_per_account`): its next `initialize` closes its oldest,
exactly as a `DELETE` would (the event stream ends, the place under `--max-sessions` is freed,
and the old id then gets 404, so its client starts a new session as the spec says). New
sessions are also rate limited per account (`mcp_inits`). Together they keep one account,
however fast it calls `initialize`, from holding more than its 8 of the server's places. One
account's `initialize`s run one at a time (other accounts' do not wait), so concurrent ones
cannot overshoot the cap or close a session another is still creating. A POST, GET or DELETE
with that `Mcp-Session-Id` and another account's token is 404 `session_not_found` (the same as
an unknown session, so a session id says nothing about who owns it), and the owner's session
is untouched. One exception: a `DELETE` with the `Mcp-Session-Id` header and no `Authorization` header ends that session as its owner (Gemini's connector ends sessions this way, and a 401 made it give up). The session id is random and unguessable, so it is the proof of ownership, and ending a session changes no study data; an unknown id gets the same 404, and every other request still needs the token. Inside the tools the loopback pin still applies, with the message `this MCP
session belongs to another account: start a new session`.

### Connecting claude.ai

Settings, Connectors, *Add custom connector*, URL `https://keystone.nryn.dev/mcp` (optionally
`?tz=Asia/Kolkata`), no client id or secret (claude.ai registers itself). Connecting opens the
GitHub sign-in, then Keystone's consent page. Claude Code:

```sh
claude mcp add --transport http keystone https://keystone.nryn.dev/mcp
```

then `/mcp` in Claude Code to sign in. The dashboard is `https://keystone.nryn.dev/`.

### Deviations and choices

* **Registration.** The spec prefers Client ID Metadata Documents, with DCR as the fallback. DCR
  is on; CIMD is implemented but **off unless `--cimd-origin` lists trusted origins**: fetching
  arbitrary client URLs from the server is server-side request forgery waiting to happen, and
  claude.ai falls back to DCR when the metadata says CIMD is unsupported. A `client_id` is
  fetched only if it starts with a configured **prefix** (origin and path, so
  `https://claude.ai/oauth/` does not trust every page on claude.ai) and is already in its
  canonical spelling (the parsed URL must equal the string, so the stored and requested ids are
  the same), and whose path holds no percent-encoded `/`, `\`, `.` or `%`, no `;` and no dot
  segment (so `https://claude.ai/oauth/..%2fother.json` or `..;/x.json` cannot reach outside
  the prefix on a server that decodes or strips them). Error pages give a fixed reason; the
  transport error and URL go to the debug log. The fetch follows no redirects, times out after 5 s, reads at most 64 KiB,
  requires a JSON `Content-Type` (`application/json` or `+json`), `client_id` equal to the URL
  and public-client auth, and is single-flight and cached as above.
* **Scopes.** One scope, `keystone`. `offline_access` is accepted and advertised by the
  authorization server but refresh tokens are issued regardless (MCP clients rely on them).
* **No JWTs.** Tokens are opaque and looked up; the resource and the authorization server are one
  process, so there is nothing to gain from self-contained tokens and revocation is immediate.
* **Two resource metadata documents.** Clients that strip the path find the origin's; the token
  is bound to `/mcp` either way.
* **Refresh reuse has a 10 s grace window**, as above, for lost responses and racing
  refreshes. The cost: for 10 s after each rotation, someone holding a copy of the previous
  refresh token can rotate it too (up to 3 times) without revoking the family, and the
  same-client check does not stop them, because a public client's `client_id` is not a secret.
  What it does not weaken: a stolen token replayed after the window still revokes everything,
  and any rotation the owner makes after the window, with a token the thief also used, is
  caught then. The window is short and capped so that a lost response does not sign students
  out; 0 turns it off (`Lifetimes::refresh_grace`).
* **Upstream URLs are not configurable** from the command line. The tests point
  `GithubConfig.endpoints` at a fake GitHub and `EmailConfig.api_base` at a fake Resend through
  `serve::start`; the binary always uses github.com and api.resend.com, so a stray flag cannot
  send students' sign-ins (or their addresses and codes) elsewhere.
* **The choice page appears only when there is a choice.** With GitHub alone, `/oauth/authorize`
  and `/auth/login` still redirect straight to GitHub (as in T7.1); with email configured they
  show the choice page (only the email form when GitHub is off).
* **An address past its own send limit is not told so**: it gets the usual page and no email,
  because "too many codes for this address" would say someone has been using it. The per-client
  and daily limits, which say nothing about an address, answer with 429 and 503 pages.

## Tools

All inputs are JSON objects; unknown fields, wrong types and
unknown question kinds are refused before the tool runs, as an `invalid_input` tool error whose
message starts `failed to deserialize parameters`. Every id the client passes
(concept, material, question, answer) follows `grade::check_id`: 1 to 64 of `a-z`, `0-9`, `-`, `_`,
starting with a letter or digit (`^[a-z0-9][a-z0-9_-]{0,63}$`). The schema states every bound and
the tool checks it again.

**Schemas are published in a Gemini-compatible subset.** Gemini's function calling accepts only an
OpenAPI-3.0-style subset of JSON Schema, and the Gemini app drops the connection after downloading
`tools/list` if a schema steps outside it. So `tools/list` carries each input schema rewritten by
`mcp::schema::gemini_compatible`: `$ref`s are inlined and `$defs`/`$schema` removed, `oneOf`
becomes `anyOf`, `const` becomes a one-value `enum`, `["string","null"]` becomes `"string"` with
`"nullable": true`, and `additionalProperties`, `default`, `title` and non-Gemini `format`s are
dropped. Types, bounds, patterns, required fields and descriptions are unchanged. Nothing is
loosened: the strictness above (unknown fields refused) is enforced when the arguments are
deserialized, not by the published schema.

**Annotations (#78).** Every tool declares explicit MCP annotations, audited against what the
tool actually writes (a test pins each tool's hints and fails on a new tool without an audit
row): `readOnlyHint` is true only for `get_question`, `why`, `at_risk`, `progress`, `recall`,
`list_subjects` and `help`, which write nothing (`help` opens no store at all).
`next_to_study` and `due_for_review` are **not** read-only: when a review falls due they apply
it (a `MasteryChange` write), so clients ask before them; a repeat applies nothing further,
so they are idempotent (only the `newly_due` report differs). Only `merge_concepts` is
destructive — it deletes the source concept, with no unmerge. `remove_concept` only retires
(its questions, answers and history stay, and `restore_concept` reverses it) and
`unlink_concepts` removes one prerequisite edge (re-addable with `add_concepts`), so neither
is destructive. Idempotent is true everywhere except `submit_answer` (a new answer each
call), `add_questions` (a repeat is refused, or mints new ids), `grade_free_text` (a repeat
is refused) and `merge_concepts` (a repeat finds the source gone); the find-or-create and
merge-on-id writers (`add_material`, `add_subject`, `add_concepts`, `link_concepts`) and the
retire/restore/unlink tools are no-ops on a repeat. `openWorldHint` is false for every tool:
they touch only the student's own store. Hints are advisory (the spec says clients must not
trust them from untrusted servers), but clients that respect `readOnlyHint` — ChatGPT does —
then run the read-only tools without asking for confirmation.

Text is refused (`invalid_input`, naming the field and the code point) if it holds a control
character (NUL included) or a bidi control (U+202A-U+202E, U+2066-U+2069), which could hide or
reorder what the dashboard shows. One-line text (material titles, concept names, choice ids and
texts, `correct_choice`, accepted answers) allows no control character at all; multi-line text
(material `source`, concept `description`, question `prompt`, `rubric`, the student's `answer`)
allows newline, carriage return and tab.

Results are returned as `structuredContent`. The text content has two blocks when a
`dashboard_url` is carried (below): the first is exactly the same JSON, so a client that only
reads text can still parse it, and the second is `Dashboard: <dashboard_url>`. When the
dashboard runs, every result whose student is known to the session carries a top-level
`dashboard_url` (the student's dashboard home) in its structured content, success or refusal
alike, and that second block names the same URL, so the link the student can click survives an
assistant summarising the structured content. The server's `instructions` tell the assistant to
show that URL as a clickable link whenever it mentions the student's progress in a session
(starting with the first mention), and never to invent one. They also tell it to explain the
daily rhythm once, early; to describe what a topic still needs in plain words; to use the
`help` tool or a `getting_started` block rather than improvising; and to end a session saying
when to come back and what that unlocks (see
[Getting started, help and prompts](#getting-started-help-and-prompts)).

A successful result also carries `links` (`page`: the dashboard page, `api`/`answers`: the JSON
behind it) when the dashboard runs: the student page at the top level, except `get_question`,
`why` and `submit_answer`, whose top-level `links.page` is the page of the concept they are
about (`?concept={id}`; `submit_answer`'s links also carry `answers`). Items about one concept
carry that concept's page on the item too. A refusal carries no `links` at all — only `code`,
`error` and, when the student is known, `dashboard_url`. With `--no-dashboard` neither
`dashboard_url` nor `links` appears anywhere, and the text is exactly the JSON. (The URLs below
are the loopback forms; in public mode the base is the configured public URL,
`https://keystone.nryn.dev`.)

| link | URL |
|---|---|
| dashboard home (every result's `dashboard_url` where the student is known; also the top-level `links.page` of a student-level success) | `http://127.0.0.1:PORT/students/{student}` |
| concept page | `http://127.0.0.1:PORT/students/{student}?concept={id}` (the SPA selects it) |
| concept JSON | `http://127.0.0.1:PORT/api/students/{student}/concepts/{id}` (history included) |
| answer log | `http://127.0.0.1:PORT/api/students/{student}/answers` |

No MCP resources are exposed: the server advertises the tools and prompts capabilities (the
prompts are the student-facing shortcuts below), and the `resources/list` and
`resources/read` methods are not implemented. The dashboard is linked from
the results themselves, which every client surfaces in some form; a resource would carry the
same URL, but clients differ in whether and how they show resources, and on a per-request server
the session's student would have to be resolved for a resource list just as for a tool call. In
public mode, a signed-out click on `dashboard_url` (or any page link) redirects to
`/auth/login?next=<the page, percent-encoded>` and lands back on the same page after signing in.

### Subjects

Topics belong to exactly one **subject** inside the student's one store (#59; the model is in
[`docs/graph-model.md`](graph-model.md#subjects)): a course, a language, a topic area. One
sign-in and one file hold every subject, and one assistant session can study them all; the
subject is how queues and counts are scoped. `add_subject` finds or creates one by name
(normalised: trimmed, whitespace collapsed, matched case-insensitively; the id is a slug of
the name, suffixed `-2`, … on a collision with a different name), and `list_subjects` lists
them with live topic and mastered counts. Every concept of one `add_concepts` call goes to
one subject: pass `subject` to name it (found or created in the same transaction). Omitted,
a record with no subjects yet gets a default named from the first linked material (else
"First subject"), a record with exactly one subject uses it, and a record with several
refuses (`invalid_input`, naming the subjects) so topics never land in the wrong subject —
when the student starts a new subject, pass its name. A prerequisite must be in the same
subject as the concept requiring it, and merges stay within one subject (both refused
`cross_subject`); `link_concepts` across subjects is allowed, and materials belong to no
subject. Mastery timing — the spread gate — is measured from each subject's own first
answer, so a later subject is never penalised for an earlier one's age.

The read tools `next_to_study`, `due_for_review`, `at_risk`, `progress` and `recall` take an
optional `subject` filter (an exact subject id, else the normalised name; unknown is
`unknown_subject`, empty is `invalid_input`): filtered, they only ever return that subject's
topics and counts, and echo `subject: {id, name}` at the top level. Filtering scopes the
returned list only: where a tool applies due transitions (`next_to_study`,
`due_for_review`), they are still applied store-wide, because they are time-based. The
`getting_started` block on `next_to_study`, `due_for_review` and `progress` likewise follows
the requested scope: it appears when that scope (the whole record, or the filtered subject)
has no live topics yet. Omitted, they cover
every subject — cross-subject recall in particular still searches everything. `why`,
`get_question` and `submit_answer` take no filter: the concept (or its question) already
implies its subject, which `why` and the study items report as `subject_id`/`subject_name`.

| tool | input | output |
|---|---|---|
| `add_material` | `id`, `title` (1-200), `source` (≤ 20 000, optional) | `material_id`, `title` (the **stored** title), `created`. An existing id keeps its stored fields (`created: false`, the input title ignored) and publishes nothing |
| `add_subject` | `name` (1-200) | `id`, `name` (the stored, normalised name), `created`, `links` (the student page). Find-or-create by normalised name (trimmed, whitespace collapsed, case-insensitive); the id is a slug of the name (`-2`, `-3`, … while a different name's subject holds it). Publishes `graph` only when created |
| `list_subjects` | none | `subjects`: `{id, name, created_at, concepts, mastered}` (live counts: retired topics keep their subject but count nowhere; a subject with only retired topics appears at zero), plus the top-level student `links`. Read-only |
| `add_concepts` | `concepts`: 1-100 of `{id, name (1-200), description (≤ 4000), prerequisites (≤ 32 ids), materials (≤ 32 ids)}`, `subject` (optional, ≤ 200): the one subject every concept of the call belongs to, by name (found or created) | `new_concepts`, `existing_concepts`, `restored_concepts` (each `{id, links}`; restored are retired concepts this call brought back, keeping their stored fields), `subject` (`{id, name, created}` or null when the call added no concepts), `new_requires`, `existing_requires` (`{concept, requires}`), `dependents_changed`, `embedding` (`queued` or `off`). A retired concept named as a prerequisite is refused (`concept_retired`). All or nothing; prerequisites and materials may be earlier entries or stored ones; a prerequisite or material repeated within one concept counts once. A prerequisite in another subject is refused (`cross_subject`), as is re-adding an existing concept under a different subject: a concept keeps the subject it was added to. Omitted `subject`: no subjects yet — a default named from the first linked material (else "First subject"); exactly one — that one; several — refused naming them (`invalid_input`). Publishes `graph` only when a concept or edge is new or a concept is restored. Candidates are advisory only: `duplicate_candidates` gives up to five vector matches per concept for the first 20 newly created concepts, and `duplicate_search` is `available` or `unavailable`. Existing IDs and retries have no candidate lookup; unavailable models or incompatible embeddings do not undo a successful write. Candidates are drawn from current stored vectors outside this add batch, so newly added concepts are not compared with each other. Lookup has a short deadline and can be unavailable; the student confirms any merge or link. |
| `merge_concepts` | `source`, `target`: concept IDs | `source`, `target`, `dependents_changed`, `links` (the student page). Explicitly merges source into target, preserving the target identity and mastery state and moving questions, history, materials and compatible edges atomically. Direct prerequisites between them are removed; cycles are refused. Both concepts must be in the same subject (`cross_subject` otherwise) |
| `link_concepts` | `source`, `target`: concept IDs | `source`, `target`, `created`, `links` (the student page). Creates a single undirected `RELATED_TO` association; repeated or reversed calls are harmless. A retired endpoint is refused (`concept_retired`). The two concepts may be in different subjects: a related link has no prerequisite or mastery effect |
| `remove_concept` | `concept_id`, `dry_run` (optional, default false) | `concept_id`, `retired` (a real run reports `true` with the new `retired_at`; a dry run reports the current state: `false` and null `retired_at` for a live topic, `true` and its timestamp for an already-retired one), `already_retired`, `retired_at`, `dry_run`, `dependents` (ids), `dependents_count`, `questions_count`, `answers_count`, `dependents_changed`, `warning` (null unless dependents rest on it), `note`, `links`. Soft-retires a topic added by mistake: it and its prerequisite edges stop counting everywhere read (study lists, progress, recall, dashboard), dependents are no longer held back by it, and its questions/answers/history stay in the record. `dry_run: true` reports the same impact and writes nothing (no graph-clock bump). Retiring again is an idempotent no-op keeping the first `retired_at`. Unknown id is `unknown_concept` |
| `restore_concept` | `concept_id` | `concept_id`, `retired: false`, `restored`, `dependents` (ids), `dependents_count`, `dependents_changed`, `note`, `links`. Clears the retirement so the topic and its prerequisite edges count again; restoring a live topic is an idempotent no-op. Unknown id is `unknown_concept` |
| `unlink_concepts` | `source`, `target`: concept IDs | `source`, `target`, `removed`, `note`, `links`. Removes the one prerequisite link `source REQUIRES target` (source is the dependent topic, target its prerequisite) and recomputes; a missing link is a harmless `removed: false` success, an unknown id is `unknown_concept`, a self-pair is `self_requires`. `RELATED_TO` links are not touched |
| `add_questions` | `questions`: 1-50, each `{kind, id?, concept_id, prompt (1-4000), ...}`: `mcq` + `choices` (2-10 of `{id, text}`) + `correct_choice`; `numeric` + `value` + `tolerance` (≥ 0, default 0); `short_exact` + `accepted` (1-20, each ≤ 200) + `case_sensitive` (default false); `free_text` + `rubric` (1-4000) | `questions`: `{id, concept_id, kind, links}` (each question's concept links), plus the top-level student `links`. **No key.** All or nothing; an existing question id is `already_exists` (keys are fixed once made) |
| `get_question` | `question_id` | `question_id`, `concept_id`, `concept_retired`, `concept_retired_at`, `kind`, `prompt`, `choices`, `answer_with` (how to answer). **Never a key.** A question on a retired topic can still be read by id (`concept_retired: true`); it is only out of the study flow |
| `submit_answer` | `question_id`, `answer` (the student's words, ≤ 4000) | `answer_id`, `concept_id`, `kind`, `correct` (`null` for free text), `grader` (`keystone` / `model`), `counts_as_evidence`, `day`, `key` (now that it is answered), `mastery` (`status`, `changed`, `transition {from, to, at, reason, evidence, cooldown_until}`, `score`, `distinct_questions`, `distinct_days`, `slips`, `spread_met`, `gates_met`, `in_cooldown`, `cooldown_until`, `review_interval_days`, `due_at`; `null` for free text), `next_step` (free text). An answer to a retired topic's question is refused `concept_retired` and records nothing; restore the topic first if the answer should count |
| `grade_free_text` | `answer_id`, `correct` | `answer_id`, `correct`, `counts_as_evidence: false` |
| `next_to_study` | `limit` (1-50, default 5), `subject` (optional: one subject's queue only) | `items`: `{concept_id, name, status, dependents, evidence_count, last_practiced_at, days_since_last_practice, rests_on_path, explanation, subject_id, subject_name, links}` in `study::next_to_study` order; `newly_due` (review transitions it applied first); `subject` echo when filtered; `note` when empty; `getting_started` when the requested scope has no live topics yet (below). Filtering scopes the returned list; the due transitions it applies are store-wide (they are time-based) |
| `why` | `concept_id` | `study::why`: status, `retired`/`retired_at`, `subject_id`/`subject_name`, dates, `evidence_count`, `direct_prerequisites`, `required_by`, `gates`; on a retired concept `blocking`/`prerequisites` are empty and the stored status and historical gates are reported (not `unknown_concept`) (`distinct_days`, `distinct_questions`, `spread`, `score`, `cooldown`, each with current, required and met), `prerequisites`, `blocking`, `blocking_chains` |
| `at_risk` | `limit` (1-100, default 20), `subject` (optional) | `at_risk` (`study::at_risk`: mastered concepts with `slipped_prerequisites`, each with its `path`), `total`, `load_bearing` (`study::load_bearing_warnings` with their `message`), `total_load_bearing`; `subject` echo when filtered — both lists then cover only that subject |
| `due_for_review` | `limit` (1-100, default 20), `subject` (optional) | `due`: `{concept_id, name, dependents, review_interval_days, due_at, subject_id, subject_name, links}`, most depended on first; `total`; `newly_due`: the `mastered -> due` transitions it applied (`{concept_id, from, to, at, reason}`); `subject` echo when filtered; `getting_started` when the requested scope has no live topics yet (below). Filtering scopes the returned list; the due transitions it applies are store-wide (they are time-based) |
| `recall` | `text` (one line, 1-1000), `limit` (1-50, default 10), `depth` (0-4, default 2), `subject` (optional: search only that subject) | `search` (`hybrid` or `keyword`), `limit`, `depth`, `results`: `{concept_id, name, description, status, dependents, recent_slips, why (direct_hit / prerequisite), reason ("direct hit", "prerequisite of Rates (depth 2, via Ratios)", "prerequisite of Ratios and Percentages (depth 1)"), depth, prerequisite_of [{id, name}] (every hit it is a prerequisite of; [] for a hit), via {id, name} or null, score, relevance, structure, anchor, signals {vector, keyword, cosine, keyword_score, matched_terms, need, slips, load}, links}` best first; `scoring` (the formula in words); `subject` echo when filtered; `note` when keyword-only (no embedder, still loading, another model, the model failed) or nothing matched. Read-only, no writer lock. See below |
| `progress` | `subject` (optional: count only that subject) | `concepts {total, retired, by_status}` (every rung; retired topics are out of `total`/`by_status` and reported as `retired`), `questions`, `answers {total, keystone_graded {total, correct, wrong}, model_graded {total, correct, wrong, ungraded}, first_at, last_at}` (questions and answers of retired topics leave these counts; their history stays in the record), `review {due, becoming_due}`; `subject` echo when filtered; `getting_started` when the requested scope has no live topics yet (below) |
| `help` | `topic` (at most 32 chars, optional): `start`, `daily`, `mastery`, `dashboard`, `mistakes` | The student guide from `src/mcp/guide.rs` (below): with no topic, `what`, `start_ways` (3), `examples` (3), `daily`, `mastery`, `dashboard`, `mistakes`, `topics`; with a topic, that section (`topic`, `title` and `text`, except `start`, which carries `what`/`start_ways`/`examples`, and `daily`, which carries `daily_rhythm`/`text`). An unknown topic is `invalid_input`, naming the topics there are. Read-only; it opens no store |

`next_to_study` and `due_for_review` first apply `mastery::apply_due_reviews` (a write): a mastered
concept whose review interval has elapsed becomes `due`, with a `MasteryChange` saying why, so the
study order sees it. `progress` only reads; its `becoming_due` counts those not yet moved.

### Getting started, help and prompts

The student-facing explanation of how Keystone works lives once, in `src/mcp/guide.rs`, and is
reused by every surface below (and, in time, by a `/help` web page, #46). A drift test
(`tests/it/mcp.rs`, `the_guide_surfaces_do_not_drift`) pins the shared sentences across the
surfaces, so editing one without the others fails the build. The words are the dashboard's
(#58): topics, Practising / Ready to start / Not ready yet / Mastered, "needs practice again",
and correct answers that count toward mastery. Every factual claim is checked against the code
it describes: the mastery gates and score in `src/mastery.rs` (score 8, at least 2 questions,
at least 3 days, the spread rule, `PRACTISING_SCORE` 3, the 48-hour wait) and
`docs/graph-model.md` ("Mastery ladder", "Forgetting and review intervals": first interval
3 days, doubling on an on-time check, kept on a late one, reset on needing practice again;
free-text answers never counting; keys hidden until answered); merging and retiring in
`src/graph.rs` (`merge_concepts` keeps the surviving topic's progress and moves its questions,
history, materials and edges; retiring a topic takes it and its prerequisite edges out of every
read while keeping its questions, answers and history, and restoring brings it back). Two things
the guide is careful about: "a little each day" is guidance, not a Keystone limit (the
distinct-days gate is what forces spacing), and the mistakes section says to retire a topic added
by mistake, or merge it into the right topic when it is a duplicate.

**A new student's first answers are never a dead end.** When the record has *no topics yet*
(not when every topic is mastered and none is due — an empty study list alone cannot tell
those apart), `next_to_study`, `progress` and `due_for_review` carry a top-level
`getting_started` block alongside their normal result:

```
getting_started: {what, start_ways[3], examples[3], daily, dashboard[, dashboard_url]}
```

`what` is one sentence on what Keystone does; `start_ways` are the three ways to begin (paste
material, name a topic, describe a course); `examples` are three things to say; `daily` opens
with the daily-rhythm sentence; `dashboard` explains the dashboard page. `dashboard_url` is
inside the block only when a dashboard is running and the student is known to the session,
and is then the same value as the top-level `dashboard_url` every result carries (the block
is built in the tool layer from its links; the top-level one is added centrally in
`src/mcp/mod.rs`). With no dashboard running the block is still present, just with no link in
it — never a dead one. Once the record has any topic, none of the three carries the block.
Detection stays inside each tool's existing store work: `progress` reuses the concept list it
already loads, and the other two make one no-topics check on the same connection in the same
read (or, when a review is due, writer) closure whose result they already compute.

**`help` reaches every client.** The `help` tool returns the same guide (`guide::help_json`):
the full guide with no topic, one section for `topic` (`start`, `daily`, `mastery`,
`dashboard`, `mistakes`, matched trimmed and case-insensitively), and an `invalid_input`
refusal naming the topics for anything else. It is pure: it validates the student id, reads no
store, takes no writer lock and no in-flight permit (there is no store work to drain), so it
answers before any store exists and creates none — a test checks that calling it on a fresh
data directory writes nothing. (On a per-request HTTP server, binding a new student can still
create that student's store before the call, as it does for every tool.) Like every other
tool it goes through the central result path, so with a dashboard running its result carries
the top-level `dashboard_url` and the `Dashboard: …` text block, and at the tool layer its
`links` name the student's page. The assistant is told to call it whenever the student asks
how Keystone works.

**Prompts, for clients that present them.** The server also advertises the prompts capability
(`enable_prompts()` in `get_info`) and answers `prompts/list` and `prompts/get`. Four fixed
prompts, no arguments (so every client handles them the same way), each expanding to one
user-role text message composed from the guide constants in `src/mcp/guide.rs`:

| name | title | expands to |
|---|---|---|
| `start_studying` | Start studying a topic | Call `help` (topic `start`) or read a `getting_started` block, explain how Keystone works including the daily rhythm, then add topics and questions (`add_material`, `add_concepts`, `add_questions`) and ask the first with `get_question` |
| `todays_review` | Today's review | Call `due_for_review` and `next_to_study`, ask one question at a time with `get_question`, submit each answer exactly as given; carries the shared call to action (below) verbatim, and ends with when to come back and what that unlocks |
| `what_am_i_stuck_on` | What am I stuck on? | Call `recall` with the student's own words, explain which earlier topics may be behind it and what to practise first, and `why` for what a topic still needs |
| `show_my_progress` | Show my progress | Call `progress` and `due_for_review`, group topics as Practising / Ready to start / Not ready yet / Mastered, say what is due and what to do first, with the dashboard link shown as a clickable link |

An unknown prompt name is a JSON-RPC `invalid_params` (-32602) error naming the prompts there
are, not an empty expansion. The prompts need no student and read no store, so they are the
same in every session. Clients vary in whether they show prompts at all, which is why the
same guidance also sits in the `help` tool and the `getting_started` block, reachable
everywhere.

**`INSTRUCTIONS`** (what `initialize` hands the assistant) now covers the student experience
as well as the tool flow: explain the daily rhythm once, early (the guide's rhythm sentence,
verbatim); show the dashboard URL as a clickable link whenever progress is mentioned in a
session, starting with the first mention, when a dashboard is running and the student is
known, and never invent one; describe what a topic still needs in plain words ("Not ready
yet: needs answers on 2 more days", or which earlier topics to master or check first), never
describing a not-ready topic that way; use `help` or a `getting_started` block rather than
improvising when the record
is empty or the student asks how it works; and end a session by saying when to come back and
what that unlocks, closing with the shared words for starting a review.

**Shared words.** The call to action "Open your assistant and say Keystone review" is shared
with the web dashboard's `ASSISTANT_CTA` (`web/src/lib/format.ts`, also in
`docs/dashboard.md`): today's-review prompt, the daily section and `INSTRUCTIONS` all carry
it word for word. Rust and TypeScript cannot be compile-checked against each other, so a Rust
test pins the exact string (`guide::ASSISTANT_CTA`) — change both together.

**Not yet verified live (owner checks).** The tests cover the protocol (tools, prompts,
capabilities over an in-process client). Still outstanding, because they need a real client
and account: on claude.ai a new student saying "use Keystone" gets a clear next step and a
clickable dashboard link without the assistant improvising; the four prompts appear in
Claude's connector menu; and a second real session is recorded on #12. None of that is claimed
by the tests here.

### Recall

`recall` is `recall::recall` (`docs/graph-model.md`, "Recall"): one Relate statement that searches
by vector and by keyword, scores each hit on absolute relevance, walks `REQUIRES` from the hits
to their prerequisites (`depth` hops, each concept once at its shortest depth) and ranks every
result

```
score     = 0.5 relevance + 0.5 anchor x structure
relevance = 1 - (1 - vector)(1 - keyword); 0 for a prerequisite the walk found that the search
            did not
vector    = clamp((cos - floor) / (full - floor), 0, 1), by the model's calibration
            (bge-small-en-v1.5: floor 0.66, full 0.82, measured; docs/graph-model.md)
keyword   = share of the search's content words (stopwords left out) found as whole words in the
            concept's name or description
anchor    = a hit's own relevance; a prerequisite's best hit's relevance
structure = 0.5 need + 0.25 slips + 0.25 load
need      = slipped 1.0, due 0.8, not_started 0.7, seen 0.6, practising 0.35, mastered 0
slips     = min(slips in the last 30 days, 3) / 3
load      = dependents / the most dependents of any concept in the guide
```

ties by depth, then id. A hit needs relevance 0.1 or more, so gibberish finds nothing
(`note: "nothing matched"`), and structure counts only as far as the search is relevant: a
slipped, load-bearing concept that barely matches cannot outrank the real match. A prerequisite
lists every hit it is a prerequisite of at its depth (`prerequisite_of`, most relevant first); the
`reason` names up to three, then "N more". So "confused about rates" brings up Rates, then the prerequisites most
likely to be behind the confusion: slipped or never-studied ones that much rests on first, mastered
ones last. The text is one-line (no control or bidi characters), 1 to 1000 characters; it is never
stored. `recall` reads concepts and mastery changes only, never questions or keys (the key scan
covers it).

### Answers and keys

`submit_answer` calls `mastery::submit_and_evaluate`, which records the answer with
`grade::submit_answer` (never the `submit_answer` query by name: that query trusts its parsed
answer to match the verbatim text) and evaluates the ladder, in one transaction it commits itself.
The tool's connection never has a transaction open, so when that call returns `Ok` the answer is
committed; only then is the key put in the result. A refused answer (`invalid_answer`: not an
option, not a number, empty) records nothing and shows no key. An exported guide (`export::without_keys`, a CLI operation,
not a tool) also leaves retired concepts out entirely (with their questions, answers and history)
and recounts `dependents` over what remains; the source store keeps everything (see
`docs/graph-model.md`, "Retiring concepts"). No other tool returns key data;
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
refused call. When the dashboard runs and the student is known, the structured content also
carries `dashboard_url` and the text has its second `Dashboard: …` block, exactly as a success
does — including a refusal for arguments that never reached the tool — but no `links`, which
successes carry and refusals never do. Two refusals carry neither: one
from binding, where no student is known to the session (no student in the request URL, or the
session is pinned to another student), and every refusal when the dashboard is not running
(`--no-dashboard`).

| code | when |
|---|---|
| `invalid_id` | a concept, material, question, answer or student id outside the id rule |
| `invalid_input` | arguments that do not match the schema, an empty required text, a duplicate id within one call, a `limit` out of range |
| `input_too_large` | a text longer than its bound, or a list with too many entries |
| `invalid_question` | a question that cannot be made (mcq key not an option, two options with one id, negative tolerance, empty rubric, ...) |
| `invalid_answer` | an answer that cannot be graded (not an option, not a number, empty); nothing recorded, ask again |
| `keys_removed` | this guide was exported without answer keys and cannot be graded |
| `already_exists` | `add_questions` with an id already stored |
| `unknown_concept` / `unknown_material` / `unknown_question` | no such id in the store |
| `unknown_subject` | a `subject` filter naming no subject in the store (by id or normalised name). An empty `subject` is `invalid_input` instead |
| `cross_subject` | the call would cross subjects: a prerequisite in another subject than the concept requiring it, a merge across subjects, or re-adding a concept under a different subject than its own. Nothing is written; use one subject per call, or `link_concepts` for a cross-subject association |
| `concept_retired` | the concept is retired: answering its questions, adding questions to it, or using it as a prerequisite, related link or merge endpoint (`remove_concept`/`restore_concept`/`unlink_concepts` on it are not refused this way). Restore it first |
| `not_applied` | `grade_free_text` for an answer that is unknown, not free text, or already graded |
| `cycle` / `self_requires` | a prerequisite that would make the concept graph cyclic |
| `conflict` | the change still overlapped another write after 5 backoff retries; nothing was applied, retry. Tool writes on one student are serialised, so this is rare: only a sustained race with the background embedding sync (or, later, another writer outside the tool layer) produces it |
| `quota_exceeded` | the public store count, logical graph bytes, or per-store node limit was reached |
| `embedding_mismatch` | the store was embedded with another model |
| `shutting_down` | the server is shutting down |
| `store_in_use` | another Keystone process holds this student's store (for example `serve --http` reaching a student whose `serve --stdio` session is running); close that session and retry. The message names no path. See [the one-process rule](clients.md#the-one-process-rule) |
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
