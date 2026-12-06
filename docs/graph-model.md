# Graph model

One Relate single-file store (`.rl`) holds one student's study guide for one subject. There is no
`student` property: the file is the student. The schema is applied on every open
(`schema::apply`); every statement is idempotent, so reopening changes nothing.

Every query lives in `queries/<name>.cypher`, one statement per file, and is loaded by name from
Rust (`keystone::queries::get("<name>")`, or the constant `queries::<NAME>`). The same files run
unchanged in the `relate` CLI (pass the `$parameters` they name).

## Nodes

| Label | Properties | Notes |
|---|---|---|
| `Meta` | `key` (`'keystone'`), `schema_version`, `embedding_model`, `embedding_dim`, `embedding_metric`, `embedding_normalized`, `timezone`, `seq`, `created_at` | One per store. The embedding contract (model, dimension, metric `'cosine'`, normalised `true`) and the student's IANA `timezone` (default `'UTC'`) are written when the store is created and never changed; `Meta::check_embedding` refuses a different contract. `seq` is the counter behind `Answer.seq` and `MasteryChange.seq` |
| `Concept` | `id`, `name`, `description`, `status`, `dependents`, `review_interval_days`, `last_correct_at`, `mastered_at`, `slipped_at`, `created_at` | `status` is one of `not_started`, `seen`, `practising`, `mastered`, `slipped`, `due`; new concepts start `not_started` with `dependents` 0 and `review_interval_days` 3. `dependents` is the number of distinct concepts that transitively require this one, kept up to date by `graph` (see Dependents). The three timestamps are null until the ladder sets them (T2.2, T2.3) |
| `Question` | `id`, `kind`, `prompt`, `choices`, `created_at` | `kind` is `mcq`, `numeric`, `short_exact` (graded by Keystone) or `free_text` (model-graded). It holds no key |
| `AnswerKey` | `key`, `created_at` | The answer key (or free-text rubric) of one question, fixed at creation. Reached only through `HAS_KEY`, and only `read_question_key` follows it |
| `Answer` | `id`, `verbatim`, `correct`, `grader`, `question_kind`, `answered_at`, `day`, `seq` | `verbatim` is the student's answer as given. `grader` is `keystone` or `model`, and `keystone` is refused on a `free_text` question; `correct` may be null for ungraded free text. `question_kind` is copied from the question when the answer is recorded. `answered_at` is event time (UTC); `day` is the student's local date (see Time) |
| `MasteryChange` | `id`, `from`, `to`, `at`, `reason`, `score`, `distinct_questions`, `distinct_days`, `spread_met`, `cooldown_until`, `seq` | One per status change; `from` is read from the concept as the change is written. `score` to `spread_met` record the ladder's inputs at the time of the change; `cooldown_until` is a datetime or null (the end of the post-slip cooldown) |
| `Material` | `id`, `title`, `source`, `added_at` | A syllabus, chapter or notes the concepts came from |

## Time

- Every timestamp is passed from Rust as UTC RFC 3339 with a `Z` (`2026-12-01T09:00:00Z`) and
  stored as a Cypher `datetime`. Queries never read the clock: none calls `datetime()` (or any
  other function) without an argument, and a test enforces it. `meta_init` takes `$now` too.
  `time::now_utc()` gives the current time in that form.
- `Query::run` checks the time parameters a query uses before running it: `$now`, `$at` and
  `$answered_at` must be present, a string, UTC and end in `Z`; `$cooldown_until` is the same when
  not null; `$day` must be an ISO date. A null, offset (`+05:30`), naive or malformed value is
  `Error::BadTimestamp` / `Error::BadDay`, and nothing is written.
- The Cypher also refuses nulls (`WHERE $now IS NOT NULL` and so on, returning zero rows), so a
  caller that skips the Rust check still cannot store a null time.
- `Meta.timezone` is the student's IANA zone. An answer's `day` is the student's local date,
  computed in Rust by `time::local_day(answered_at, timezone)` (`jiff`, with a bundled tz
  database) and passed to `record_answer` as `$day`. Late-evening answers in Kolkata land on the
  next UTC day, so the stored `day`, not the UTC date of `answered_at`, is what "distinct days"
  counts.

## Ordering

`Answer.seq` and `MasteryChange.seq` come from one counter on the Meta node, incremented in the
same statement that creates the node, so they are strictly increasing and unique even when
timestamps tie. History queries (`list_answers`, `concept_history`) order by `seq`.

## Relationships

| Pattern | Meaning |
|---|---|
| `(:Concept)-[:REQUIRES]->(:Concept)` | The target is a prerequisite of the source. `create_requires` refuses self-loops and cycles of any length; `delete_requires` removes one. Written through `graph` (see Concept-graph writes) so `dependents` stays current |
| `(:Question)-[:TESTS]->(:Concept)` | The question is evidence for that concept |
| `(:Question)-[:HAS_KEY]->(:AnswerKey)` | The question's key. No query other than `create_question` and `read_question_key` mentions it, and a test runs every read and checks no returned value holds a key |
| `(:Answer)-[:ANSWERS]->(:Question)` | An answer to that question |
| `(:MasteryChange)-[:OF]->(:Concept)` | The concept whose status changed |
| `(:MasteryChange)-[:EVIDENCE]->(:Answer)` | The answers that caused the change (zero or more); only answers to questions that test the same concept are linked |
| `(:Concept)-[:FROM_MATERIAL]->(:Material)` | The concept was extracted from that material |

## Schema

| Statement | Kind |
|---|---|
| `schema_meta_key_unique` | Uniqueness constraint on `Meta.key` |
| `schema_concept_id_unique`, `schema_question_id_unique`, `schema_answer_id_unique`, `schema_mastery_change_id_unique`, `schema_material_id_unique` | Uniqueness constraints on `id`; each owns the range index used for id lookups |
| `schema_concept_status_index` | Range index on `Concept.status` |
| `schema_answer_answered_at_index` | Range index on `Answer.answered_at` |
| `schema_concept_fulltext` | Full-text index `concept_text` on `Concept.name`, `Concept.description` (keyword half of `recall`) |

The vector index on concept embeddings is not created yet: it arrives with embeddings (T5.2), sized
from the Meta node's `embedding_dim`.

## Rules for queries

- Variable-length walks are bounded to `*1..12` (or `*0..12`), with one narrow exemption: the
  cycle check in `create_requires` is an unbounded `EXISTS { MATCH p = shortestPath((b)-[:REQUIRES*1..]->(a)) RETURN p }`,
  marked `// walk-exempt: existential cycle check` on its line. A test allows that marker only
  there, only on an unbounded walk inside `EXISTS` and `shortestPath(`, and fails on any other
  use. Why `shortestPath`: a plain `EXISTS { (b)-[:REQUIRES*1..]->(a) }` is unbounded too, but when
  there is no path (the usual case for a valid edge) Relate enumerates paths, which took 30 s on
  a 4 x 13 diamond DAG. `shortestPath` is a search with a visited set and takes microseconds there.
  Counting or listing over a bounded walk also enumerates paths (see `spike/SPIKE.md`).
- **Transitive walks are driven from Rust, one layer at a time** (`graph_walk::walk`). A single
  `*1..N` query that lists reachable concepts costs one row per path: 10 s for a 4 wide x 9 layer
  DAG where every concept requires every concept in the next layer, and a depth cap only hides the
  cost by silently dropping everything deeper. `prerequisite_layer` returns the direct
  prerequisites of a list of ids (`$frontier`); Rust keeps a visited set, so each concept is
  expanded once, the cost is polynomial in the reachable subgraph and there is no depth limit.
  `dependent_layer` is the same query the other way (`graph_walk::concept_dependents`: what rests
  on a concept).
- **Layer queries seek the `Concept.id` index**: `UNWIND $frontier AS fid MATCH (c:Concept {id: fid})-[:REQUIRES]->...`.
  The T1.1 form, `MATCH (c)-[:REQUIRES]->(p) WHERE c.id IN $frontier`, planned as an `Expand`
  over every `REQUIRES` edge with a filter (EXPLAIN shows no index), so each layer cost
  O(concepts); the UNWIND form plans as `NodeByLabelSeek RANGE INDEX c:Concept(id)` per id, so a
  layer costs O(frontier). See Dependents for the numbers.
- `dependents` is stored on each concept and recomputed when the concept graph changes, not on every
  answer (see Dependents).
- Writes that create nodes by id use `MERGE … ON CREATE SET` where a retry from the chat should be
  harmless (`create_concept`, `create_material`, `create_requires`, `link_concept_material`), and
  `CREATE` where a repeat is a bug (`create_question`, `record_answer`, `record_mastery_change`),
  so the uniqueness constraint reports it. `create_concept` keeps the existing fields on a repeat;
  `update_concept` is how a name or description is corrected (it never touches status or the
  ladder fields, and returns no row for an unknown id).
- **Guarded writes return zero rows when refused**, and write nothing. `Query::run_applied` turns
  that into `Error::NotApplied { query }`. The guards: `record_answer` refuses an unknown
  question, a grader other than `keystone` or `model`, `keystone` on a `free_text` question, and a
  null time or day; `record_mastery_change` refuses an unknown concept, a `$to` that is not one of
  the six statuses, and null time or ladder fields, and it returns `linked`, the number of
  evidence answers linked (only those that answer a question testing that concept); `update_concept`
  refuses an unknown id and null fields; `create_requires` refuses missing concepts, self-loops and
  cycles; `delete_requires` returns no row when the edge is not there; `set_dependents` returns
  how many concepts it updated and `graph` refuses (and rolls back) unless that is all of them;
  all writes that take a time refuse null.
- Answer keys never leave through a read: see `AnswerKey` above.

## Concept-graph writes

`src/graph.rs` is the write path for concepts and prerequisites. Every call is one Relate
transaction (`Connection::begin` / `commit`; `graph::atomically`) holding the change **and** the
dependents recompute, so a refusal or a failure anywhere (a guard, a statement, the recompute's own
write) rolls everything back: no half-added batch, no stale `dependents`. Reads inside the
transaction see its uncommitted writes, which is what lets the recompute count the new edges. If
the caller already has a transaction open, the call joins it and the caller commits.

| Call | Does |
|---|---|
| `add_concepts(conn, materials, concepts, now)` | Creates the materials, the concepts, their `FROM_MATERIAL` links and their `REQUIRES` edges (prerequisites may be in the same call or already stored), then recomputes. Idempotent: existing concepts, materials and edges are kept |
| `add_requires(conn, from, to)` | One edge, then recompute |
| `remove_requires(conn, from, to)` | Deletes one edge, then recomputes; `false` (and nothing written) when there was no such edge |
| `change(conn, f)` | Any other concept-graph change `f`, then recompute, atomically |
| `recompute_dependents(conn)` | The recompute on its own, inside the caller's transaction |

A refused edge is a typed error, worked out after `create_requires` returns no row:
`Error::UnknownConcept(id)`, `Error::SelfRequires(id)` or `Error::Cycle { from, to }`; an unknown
material is `Error::UnknownMaterial(id)`. `update_concept` changes only name and description, so it
never needs a recompute.

## Dependents

`Concept.dependents` is the number of distinct concepts that transitively require a concept: the
"holds up 6 concepts" of a load-bearing warning, and the node size on the dashboard.

**How it is computed.** `recompute_dependents` reads every concept's id and stored count
(`list_dependents`) and every edge (`list_requires`), counts in Rust, and writes back only the
counts that changed, in one `set_dependents` statement (`UNWIND $rows ... SET`). The count is
bitset dynamic programming over a topological order (`graph::count_reachable`): a concept's
dependents are the union of its direct dependents and theirs, one OR of n/64 words per edge.
Nothing enumerates paths, so the dense diamond costs no more than a chain.

**Whole store, every change.** Only the changed edge's target and its prerequisites can change
count, so recomputing just those looks cheaper, but counting them still needs every concept above
them, and the prerequisite and dependents walks to find both sets cost one query per layer. A
one-off experiment compared the two (affected only: prerequisite walk from the edge's target,
dependents walk from that set, the same count and write; release build, one run on a machine
shared with another build, so ±30%). Per change, including the edge write, for three edges (near
the top, middle and bottom of the store):

| Store | Whole store | Affected only |
|---|---|---|
| 4 × 9 diamond (36 concepts) | 2.7–6.0 ms | 9.0–11 ms |
| random, 200 concepts, 393 edges | 3.0–6.7 ms | 5.6–11 ms |
| random, 2,000 concepts | 29–31 ms | 51–92 ms |
| random, 10,000 concepts | 0.24–0.34 s | 0.31–0.77 s |
| chain, 2,000 concepts | 21–33 ms | 113–287 ms |
| chain, 10,000 concepts | 0.12–0.14 s | 0.70–1.6 s |

The whole-store recompute won or tied everywhere, is the simpler code, and cannot miss a concept.
At study-guide sizes (tens to a few hundred concepts) a change costs a few milliseconds.

**Not the layer walk.** The layer loop is right for one concept's prerequisites or dependents. For
every concept's count at once, a reverse walk started from every concept is a single layer that
returns every edge, and through `dependent_layer` that layer seeks the id index once per concept:
172 ms at 10,000 concepts against 65 ms for `list_requires`, which reads the same edges without a
frontier. So the recompute reads the edge list directly. A `count` over a variable-length walk is
never used (it enumerates paths: 10 s on the 4 × 9 diamond).

**Layer query, before and after the index seek** (`cargo test --release --test concept_graph --
--ignored --nocapture`, `bench_layer_query_and_dependents_recompute`):

| Store | 1-id frontier | 100-id frontier | 100-deep walk |
|---|---|---|---|
| chain, 10,000 concepts | 19.1 ms → 0.28 ms | 21.1 ms → 1.8 ms | 2.5 s → 12.8 ms |
| random, 10,000 concepts | 1.3 ms → 0.14 ms | 1.3 ms → 2.6 ms | |
| random, 2,000 concepts | 0.36 ms → 0.14 ms | 1.1 ms → 1.8 ms | |
| random, 200 concepts | 0.14 ms → 0.18 ms | 1.1 ms → 1.9 ms | |

The old form's cost depended on which end the planner expanded from (from the prerequisite side
on the chain, 19 ms per layer; from the concept side on the random graph, a 1.3 ms scan), but was
always proportional to the store. The seek costs about 20–25 µs per frontier id whatever the store
size, so it is slower only for frontiers of more than about 50 ids in a store of thousands, which
a study guide's walks don't reach. Kept: the seek.

The bench also prints the recompute cost per change on those stores (random 200: 3–5 ms; 2,000:
25–30 ms; 10,000: 0.17–0.19 s) and a recompute that writes every count (10,000 concepts: 0.5–0.8
s), the worst case, which only a bulk load reaches.

## Who can read the answer keys

Keystone never returns a key: no MCP tool or dashboard panel runs `read_question_key`, which only
the grader uses after an answer is submitted. But the keys are stored in the `.rl` file, so anyone
who opens the raw file (for example in the `relate` CLI) can read them:

| Where the file is | Who can read the keys |
|---|---|
| The committed sample guide | Anyone. It is sample data, meant to be opened in the `relate` CLI |
| A student's own machine (local MCP) | The student, and any local tool with access to the file once `keystone serve` has released its lock. The student would only be cheating themselves; the chat model still can't read a key or misreport an answer through MCP |
| A guide handed to a tutor or classmate | The recipient, for every question, including ones they haven't answered yet |
| The server, in HTTP mode with many students | Only whoever can read the server's data directory. Clients see only the named queries |

The rule that a key is never returned covers what Keystone serves. It does not cover access to the
file itself.

## Schema versions

`SCHEMA_VERSION` is 2 (version 1 kept the key on `Question` and had no timezone, `day`, `seq` or
ladder fields). `schema::apply` reads the Meta node first and fails with `Error::SchemaVersion`,
before changing anything, if the store's version is not exactly this build's: a newer store may
mean things this build does not know, and there is no migration for an older one. `schema::open_read_only(path)`
opens a store without applying anything (for the dashboard) and returns its Meta, with the same
version check.
