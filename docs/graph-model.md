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
| `Concept` | `id`, `name`, `description`, `status`, `dependents`, `review_interval_days`, `last_correct_at`, `mastered_at`, `slipped_at`, `created_at` | `status` is one of `not_started`, `seen`, `practising`, `mastered`, `slipped`, `due`; new concepts start `not_started` with `dependents` 0 and `review_interval_days` 3. The three timestamps are null until the ladder sets them (T2.2, T2.3) |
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
| `(:Concept)-[:REQUIRES]->(:Concept)` | The target is a prerequisite of the source. `create_requires` refuses self-loops and cycles of any length |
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
  expanded once, the cost is polynomial in the reachable subgraph and there is no depth limit. **T1.2's dependents recompute must use the
  same approach**: a layer query that follows `REQUIRES` the other way, run through
  `graph_walk::walk`, not a variable-length pattern.
- `dependents` is stored on each concept and recomputed when the concept graph changes, not on every
  answer.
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
  cycles; all writes that take a time refuse null.
- Answer keys never leave through a read: see `AnswerKey` above.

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
