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
process (`docs/mcp.md`); MCP tool results link to its pages. The student page is described under
[The page](#the-page) below, in the order a student meets it.

**Public mode** (`keystone serve --http --public-host HOST`, `docs/mcp.md`, *Hosted*) serves the
same page and API on the public host, behind sign-in (`/auth/login`, a
`__Host-keystone-session` cookie: `HttpOnly`, `Secure`, `SameSite=Lax`). `/` is the landing
page for everyone, signed in or out (#74): a signed-in visitor gets the landing page with
their name and a *My dashboard* link in the header, never a list of students. The all-students
list lives only at `/operator`, linked from nowhere, and only the configured operator
(`--operator` / `KEYSTONE_OPERATOR`) sees it there. For anyone else `/operator` is
indistinguishable from an unknown path: signed-out, the same JSON 404 as any signed-out
unknown path; signed-in, the same SPA shell fallthrough as any signed-in unknown path, and
the page renders the same generic 404 view (the operator is told apart client-side — their
`/auth/me` alone carries `operator: true` — and only their `/api/students` lists everyone).
With no operator configured, signed-in `/operator` is likewise just the shell. In loopback
mode there is no operator concept, so `/operator` serves the same chooser as `/` (loopback
trust).
A signed-in student otherwise sees **only their own store**: `/api/students` lists just them
(once their store exists), any other student's API path is 404 (the same as a student who does
not exist), an API request without a session is 401 `unauthenticated`, and only a GET of a
real page (`/students/{id}`) without one is redirected to sign in; every other unknown path,
`/.well-known/…` included, is a plain 404, so probing the server starts no sign-in. Signing
out is a POST with the CSRF token from `/auth/me`. The API stays read-only; nothing else
writes.

**Whose name, shown where (#74).** The dashboard header and the student heading show the
person's name from `/auth/me`: the GitHub profile name (refreshed at each sign-in, sanitised,
the login when none is stored), or the address for an email account. The internal student id
appears in no visible text in public mode — only in URLs. In loopback mode there is no
sign-in, and the heading stays the student id, as the chooser's does.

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
Retired concepts are excluded from every panel above (the named queries filter them, #53); a
retired concept's detail route still answers by id, with its history.

| route | body |
|---|---|
| `/api/students` | `{"students": [id]}` from the regular `.rl` files in the data directory |
| `/api/students/{id}/concepts` | `{"student", "concepts": [{id, name, status, dependents, subject_id, subject_name}], "edges": [{from, to}]}` |
| `/api/students/{id}/concepts/{cid}` | the concept, `history`, and transitive `prerequisites` / `dependents` |
| `/api/students/{id}/answers?limit=N` | `{"student", "total", "answers"}`, newest first (default 200, at most 1000) |
| `/api/students/{id}/panels?concept=ID` | read-only study, risk, due, question prompts, mastery history, a per-concept mastery checklist for every concept (`checklists`), the selected concept's gates (`why`), and `subjects` (`{id, name, created_at, concepts, mastered}` with live counts, #59); study and due rows carry `subject_id`/`subject_name` |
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

### Read performance, and the slow-request log (#87)

A public-mode API request passes four stages: the session viewer lookup, the account-admission
lease (a *shared*, non-blocking file lock: readers never wait on it or each other; only account
deletion takes it exclusively, #83), the store open/connect, and the query itself. The last two
run on blocking threads with a fresh connection per request, and nothing in the path serialises
same-student reads — measured concurrently they scale with cores. When a whole request takes
over 500 ms the guard logs `slow dashboard request` at `info` with `total_ms` and the per-stage
`viewer_ms`, `admission_ms`, `check_ms` (the request-budget check), `open_ms` (store
open/connect, recorded even when the open fails) and `query_ms`, so a burst can be attributed
to a stage from the log alone.

The panels handler evaluates every concept's mastery checklist. Each evaluation needs the
concept's *subject start* (the earliest answer in its subject, for the spread gate), and that
scan is O(answers in the subject): reading it per concept made `/panels` O(concepts × answers)
— on a 133-concept synthetic store, 1.15 s of a 1.16 s request, and several tabs refreshing
together queued seconds behind seconds on a 2-core box. `mastery::SubjectStarts` now reads each
subject's start once per snapshot (the dashboard panels and `apply_due_reviews` share one cache
per request/transaction; the reports are unchanged, as a subject start depends only on stored
answers), which brought that store's `/panels` to ~105 ms solo and ~230 ms worst under a
12-request mixed burst on 2 cores. `tests/it/dashboard_perf.rs` is the regression test; with
`DASHBOARD_PERF_STORE` pointing at a copied production `.rl` it runs the same burst against a
real store (`DASHBOARD_PERF_LOG=1` turns the stage logs on).

The page polls only while its tab is visible (#87): the minute clock refresh and event-driven
refetches are skipped in a hidden tab (`shouldPollNow` in `web/src/lib/live.ts`), and becoming
visible again refetches immediately. Several open tabs therefore no longer multiply this work
in lockstep; the visible tab still refreshes on every change event, reconnect, and minute tick.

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
Keystone's own values in `web/src/app.css`. Answers are rendered as text only. The page keeps
that subscription (`web/src/lib/live.ts`): every rebuilt panel below still refreshes on a change
event, on reconnect, and once a minute so newly due reviews appear — while the tab is visible;
a hidden tab polls nothing and refetches on becoming visible (#87, see "Read performance").

### Order on the page

The page answers three student questions first — what to do today, how close each topic is, and
what unlocks next — then shows everything else. All of the derivations are pure functions in
`web/src/lib/format.ts` (`buildToday`, `groupTopics`, `unlocksNext`, `formatChecklist`,
`topicNotes`, `progressByDay`), unit-tested without a browser.

**Subjects (#59).** When the record has subjects, a **Subject** switcher sits above Today:
`All subjects` (the default) plus one option per subject from the panels `subjects` list.
Choosing one scopes Today, Your topics, What unlocks next, the map and History (answers and
progress by day) to that subject's topics; All subjects shows everything, as before. The
choice is remembered in this browser per student (`localStorage` key
`keystone-dashboard-subject:{student}`, like the developer toggle); a stored choice the
record no longer has falls back to All subjects, and a record with no subjects (an older
response, or none added yet) shows no switcher. The builders take the choice as an optional
`subjectId` (omitted: every subject), filtering by each concept's `subject_id` — from its
concept row, or from the study/due row's own subject when present. The topic detail panel is
not scoped: a selected topic shows its own detail whatever the switcher says.

**1. Today.** One sentence and a short list. Due checks (`due`, stored and projected elapsed
reviews alike) come first, then the ready-to-study frontier (`study`: not mastered, every direct
prerequisite mastered, server-ordered). Each item's reason comes from that topic's checklist:
days still needed (`2 more days to master …`), spacing still needed, questions or score points
still needed, or that one more good answer should master it. A topic in its post-slip rest
(`cooldown`) is not offered today, and neither is a topic already practised today (a correct
Keystone-graded answer — the only kind that advances the distinct-day gate) whose remaining
gates are only time-based (distinct days, spacing) — both instead set the next useful day
(tomorrow, the earliest day another answer helps; mastery may need further days after that),
and the sentence says when to
come back (`Nothing useful to answer today. Come back on …`). The server caps the frontier at
5 topics and due checks at 20; the answers snapshot behind "practised today" is the newest 100,
so in a very long history today's answer could be missed — that only ever offers a topic a day
early, never hides a due check. With no topics, with
everything mastered and nothing due, or with everything still blocked behind a prerequisite, the
sentence says so plainly. The section ends with the shared call to action, exactly:
`Open your assistant and say Keystone review` (the `ASSISTANT_CTA` constant in
`web/src/lib/format.ts`).

**2. Your topics.** One row per concept, grouped. Stored statuses map to student groups and
words as follows (the mapping is `topicGroupOf`/`PLAIN_STATUS` in `format.ts`):

| stored status | student group | shown as |
|---|---|---|
| `practising`, `seen`, `slipped` | Practising | Practising / Started / Needs practice again |
| `not_started` | Ready to start if every direct prerequisite is frontier-ready, else Not ready yet | Not started yet |
| `mastered`, `due` | Mastered | Mastered / Mastered, due for a check |

"Frontier-ready" is the canonical study-frontier rule (`next_to_study*`): stored status exactly
`mastered` **and** not projected due at the snapshot. A prerequisite that is stored `due`, or
stored `mastered` but projected due (its review interval has elapsed), does not count — its
dependent is Not ready yet, Today offers the due check first, and the row note says
`Check … first.` for the due ones and `Master … first.` for the rest. A Not ready yet row names
those direct prerequisites; "Ready when you are." appears only on a truly frontier-ready row. Each row shows the plain
status word and, where the panels checklist is present, the checklist as progress —
`Score 5/8 · Days 1/3 · Questions ✓` from `score.current`/`required_mastered`,
`distinct_days` and `distinct_questions` at the snapshot time (`mastery::evaluate_concept` for
every concept, from correct Keystone-graded answers only — the same gates the selected
concept's `why` reports; stored-due topics reuse the report already computed for the due list).
A ✓ means that gate is met (current >= required — gates can overshoot, like score 11/8, and
show the tick rather than the numbers); below the required amount the numbers show progress.
A mastered or due topic appends `— complete`, and its note never carries gate-deficit wording
(mastered is sticky even when the spacing gate reads unmet on paper, since the spacing
requirement grows with the subject span): it reads `Mastered.` — or, when due,
`Mastered. Due for a quick check today.` — plus any worth-rechecking note. The next-step note
for other statuses derives from the same numbers:
resting until a date, come back tomorrow for the next distinct day once practised today, answer
today for the next distinct day, spacing still needed, due for a quick check, or — for a mastered
topic — worth rechecking because a topic it needs first needs practice again (the panels `risk`
list; the graph uses the full `risk_ids`). A slipped topic other topics need first says so. If an
older panels response has no `checklists`, rows show the status word only.

Selecting a topic opens its detail panel here: the same checklist and next-step note, what it
needs first, what needs it later, and how it got here as plain stage-to-stage transitions (the
stored reason text is not shown). Blockers come from `why.blocking_chains` roots and get the
same check-first / master-first split as the topic rows (`blockerSplit` in `format.ts`).

**3. What unlocks next.** For every not-yet-mastered topic whose direct prerequisites are all
frontier-ready except a set of one to three (a due prerequisite is part of that set — checking
it is required too), dealing with exactly that set unlocks it; topics are grouped by that exact
set, worded by kind (`Master Alpha and Beta and you unlock …`, `Check Alpha and you unlock …`,
or mixed: `Check Alpha and master Gamma and you unlock …` — `unlockSentence`/`unlockParts` in
`format.ts`). Targets already started (`seen`/`practising`/`slipped`) are not "unlocked" but
finished: `…, then you can finish …`, or mixed `…, then you unlock X and can finish Y`.
Mastered and due topics are not listed here at all (mastering a prerequisite again neither
unlocks nor finishes them); a mastered topic whose prerequisite slipped appears instead with
its worth-rechecking note on its row and the red outline on the map.
Closest sets first, first
three groups shown. It is derived from the concepts-and-edges response; no extra API field was
needed (the checklist above was the one genuine gap, and is why `checklists` exists).

**4. The map.** The concept graph, below the unlocks (#72). Each topic is a compact pill with
its name inside (the alternative `dot` style — a small status dot with the label beside it —
is behind the `nodeStyle` prop / `?nodeStyle=dot`; the pill is the default on the dashboard
and the landing page because it keeps the name in the node, caps a column at the pill width
for long names, and gives a bigger click target; screenshots of both are in
[media/topic-map/](media/topic-map/README.md)). Full names are wrapped (never truncated),
with the full name, plain status and dependents count as the hover title and accessible name;
the status word no longer sits under every node — the pill's fill (and dashed outline for
due) carries it, per the key. Prerequisites are on the left and every prerequisite edge is a
curved arrow pointing at the topic that needs it next, stopping at the node's edge, in the
`--accent` theme colour in both themes. How many topics need a topic now only thickens its
outline a little (dots grow just 6–10px). A red ring means *worth rechecking*: a mastered
topic a needed-first topic of which now needs practice again (the panels `risk_ids`, every
such topic). Layout is pure (`layoutTopicMap` in `format.ts`): depth layers left to right,
barycentre ordering within a layer to cut crossings, and spacing from the labels (a
deterministic per-character width estimator sizes each pill; a column is as wide as its
widest label) instead of the old fixed 220×170px cells. A synthetic 27-topic subject
(widest layer 8) lays out 796×320px — inside the map box's 36rem (576px) height with no
vertical scrolling at laptop width, where the old cells were ~1390px tall; the 36rem cap
remains only as a safety valve (about a dozen two-line pills in the widest layer fit it,
and at phone width the map scrolls sideways instead of squeezing). Hovering or focusing a
topic highlights its direct prerequisites and dependents and dims the rest; clicking (or
Enter/Space) opens it, and focus order follows the layers. In All subjects mode each subject
is its own headed group (no edges cross subjects); a chosen subject is the single group.
The browser test records a wrong answer for Fractions and checks that its direct and
transitive dependents become marked without a reload.
[Screenshot after the simulated slip](media/concept-graph-slip.png)

**Owner acceptance outstanding (#72).** The compact map is covered by unit and Playwright
tests and screenshots, but the owner's own 27-topic record has not yet been checked against
it; that acceptance is still to do and must not be read as done.

**5. History.** The answers table with plain columns — When, Topic, Question, Your answer,
Result (correct / incorrect / ungraded; no grader column) — newest first, with the full total.
Below it, progress by day in the study timezone: topics mastered that day, and topics that then
needed practice again (transitions counted exactly as the old progress panel counted them;
Keystone has no persisted study-session IDs).

Dashboard GETs project elapsed reviews as due, so the study frontier matches MCP after it applies
those reviews. The risk and load-bearing lists behind the notes show up to 20 entries each and
report their full totals; `risk_ids` carries every marked topic for the map.

**Empty states.** Every panel says when it fills:

| panel | when empty, it says |
|---|---|
| Today | nothing to answer today (no topics yet / everything mastered / first master a Not ready yet topic), or the next useful day to come back on |
| Your topics | three branches: with no topics at all, one sentence (no topics yet — topics appear when the assistant adds a chapter) and no group headings; with a subject selected that has none, "No topics in this subject yet."; otherwise each group always renders, and an empty group says what appears there (topics started, topics ready, topics still waiting, topics mastered) |
| Topic detail | the panel exists only once a topic is selected; within it, nothing needed first (appears when a prerequisite is added), nothing needs it yet (appears when a dependent is added), no changes yet (appears after answers move the topic between stages) |
| What unlocks next | nothing is one step away yet; it fills in as soon as mastering a few topics would unlock another |
| The map | no map yet; it appears once topics and what each needs first are added |
| History (answers) | no answers yet (or none in the selected subject); answers appear after the first session |
| History (progress by day) | this fills in after a topic is mastered, or mastered and then needs practice again |

### Developer details, and the words

Every query disclosure sits behind one **Show developer details** checkbox in the page heading:
off by default, remembered per browser in `localStorage` under `keystone-dashboard-dev-details`
(`1`/`0`), and gating all disclosures at once (they are not rendered while it is off). When on,
each disclosure shows the named read queries compiled from the query registry and POSIX-shell
commands for Relate 1.6, using the panel snapshot's time and elapsed-due IDs and binding selected
concept IDs as JSON parameters. For a different student store, replace `samples/algebra.rl` with
the path to a copy of that store. If a writer holds the original file, close it first. Graph walks
repeat layer queries with the newly reached IDs as the next frontier. Replay against the same
unchanged store to match the displayed snapshot. The student-scoped panels response exposes a
fixed allowlist of read query texts.

Student words live in one place, `web/src/lib/format.ts` — the glossary `PLAIN_STATUS` and
`TOPIC_GROUPS`, the grouping/checklist/today derivations, the `ASSISTANT_CTA` string above, and
the developer-toggle key. Anything student-facing added later (notably #56) must reuse that
glossary and that exact call-to-action wording rather than coining new terms.

A Playwright test (`BANNED_TERMS` in `web/e2e/dashboard.spec.ts`) greps the rendered default
view for internal words: `rests on`, `slipped`/`slipping`, `evidence`, `grader` (and the phrase
`grader keystone`), `at risk`/`at-risk`, `load-bearing`, `Show the query` (default view only),
`store timezone`, `Keystone process`, and snake_case internal names such as `not_started`
(`practising` stays: it is the student group word). The scope is page chrome — headings, labels,
notes and buttons in the default view — not user data: the brand *Keystone*
(header, title, call to action) is allowed, and user data — a topic or material legitimately
named with a word like "evidence", or text a student typed — is not chrome. The test therefore
runs on the seeded demo students, whose names, prompts and answers contain none of the banned
words; a store whose own words contain them would need the same scoping judgement, not a bigger
denylist.

**Outstanding owner check.** The structure above is built so a first-time student can answer
"what today, how close, what next" in ten seconds, but that check on the owner's own record
(27 concepts after a first real session) has **not** been done and must not be read as done;
it needs the owner opening their dashboard and confirming.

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
  Done-when test is `sse_client_hears_an_answer_and_a_fresh_fetch_shows_it`; the panels test
  also asserts the per-concept `checklists`).
- `cd web && npm test`: vitest (error parser, the live-refresh logic against the exact SSE bytes
  the server writes, Chaaya's `contrastGate` and `checkTokens` on `app.css`, and the pure page
  helpers in `format.ts`: status-to-group mapping, checklist formatting, today/next-day and
  unlocks derivations). `npm run check` is svelte-check.
- `cd web && npm run build && (cd .. && cargo build --example dashboard_demo --example
  public_demo) && npx playwright test`: drives the real binary in Chromium; a page loads a
  student, an answer is submitted by the writer, the page updates with no reload; axe finds no
  serious violation in both themes. `e2e/dashboard.spec.ts` also covers the new page order,
  checklist progress, the developer toggle (off by default, remembered, revealing every query
  disclosure), the banned-words default-view check, the mastered and slipped graph states, and
  zero-topic and practising-only students fed by route interception (the demo seeds only `ann`
  and `graph-demo`), the latter also covering the empty topic groups and empty detail panel in
  the browser. The map tests (#72) cover the arrowheads, the worth-rechecking ring, hover/
  focus highlighting and node activation, and a route-intercepted 27-topic two-subject record
  fitting its box in All and single-subject modes; `TOPIC_MAP_SCREENSHOTS=1` captures
  `docs/media/topic-map/` (see its README). The landing spec asserts the hero map's real
  sample topics, arrows and non-interactivity.
  `e2e/public.spec.ts` runs public mode (`public_demo`) behind a TLS proxy with a throwaway
  `openssl` certificate and submits Keystone's own sign-in, consent and sign-out forms, checking
  the `Origin` and `Sec-Fetch-Site` Chromium sends, including from pages forced to `no-referrer`
  (Chromium's `Origin: null`). The demo servers are started with `timeout 120`.
