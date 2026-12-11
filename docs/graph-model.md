# Graph model

One Relate single-file store (`.rl`) holds one student's study guide, which may span several
subjects (see Subjects). There is no
`student` property: the file is the student. The schema is applied on every open
(`schema::apply`); every statement is idempotent, so reopening changes nothing (the one
exception is the #59 subject migration on a pre-subject store, which is itself idempotent).

Every query lives in `queries/<name>.cypher`, one statement per file, and is loaded by name from
Rust (`keystone::queries::get("<name>")`, or the constant `queries::<NAME>`). The same files run
unchanged in the `relate` CLI (pass the `$parameters` they name).

## Nodes

| Label | Properties | Notes |
|---|---|---|
| `Meta` | `key` (`'keystone'`), `schema_version`, `embedding_model`, `embedding_dim`, `embedding_metric`, `embedding_normalized`, `timezone`, `seq`, `created_at` | One per store. The embedding contract (model, dimension, metric `'cosine'`, normalised `true`) and the student's IANA `timezone` (default `'UTC'`) are written when the store is created and never changed; `Meta::check_embedding` refuses a different contract. `seq` is the counter behind `Answer.seq` and `MasteryChange.seq` |
| `GraphClock` | `key` (`'keystone'`), `version` | One per store, created by `schema::apply`. Every concept-graph change increments `version` first, in its own transaction, so two overlapping changes always write the same node and Relate makes the second one conflict (see Concept-graph writes). Separate from Meta because every answer bumps `Meta.seq`, and answers must not conflict with graph changes |
| `Concept` | `id`, `name`, `description`, `status`, `dependents`, `review_interval_days`, `last_correct_at`, `mastered_at`, `slipped_at`, `created_at`, `retired_at` | `status` is one of `not_started`, `seen`, `practising`, `mastered`, `slipped`, `due`; new concepts start `not_started` with `dependents` 0 and `review_interval_days` 3. `dependents` is the number of distinct concepts that transitively require this one, kept up to date by `graph` (see Dependents). The three timestamps are null until the ladder sets them (T2.2, T2.3). `embedding` (a `VECTOR<FLOAT32>(dim)`) and `embedding_text` (the text it was made from) are written by `embed` (see Embeddings and search); null until then. `retired_at` is a datetime while the concept is retired and null (or absent on stores written before retiring existed) otherwise; a retired concept's node, questions, answers and history are kept, and read queries exclude it (see Retiring concepts) |
| `Question` | `id`, `kind`, `prompt`, `choice_ids`, `choices`, `created_at` | `kind` is `mcq`, `numeric`, `short_exact` (graded by Keystone) or `free_text` (model-graded). `choice_ids` and `choices` are an mcq's option ids and texts, in order (absent for other kinds). It holds no key |
| `AnswerKey` | `kind`, then per kind `choice` (mcq), `value`, `tolerance` (numeric), `accepted`, `normalized`, `case_sensitive` (short_exact) or `rubric` (free_text); `created_at` | The answer key of one question, fixed at creation and never changed. Reached only through `HAS_KEY` (see Questions and grading) |
| `Answer` | `id`, `verbatim`, `correct`, `grader`, `question_kind`, `answered_at`, `day`, `seq`, `graded_at` | `verbatim` is the student's answer as given. `grader` is set by the query from the question's kind, never passed in: `keystone` (mcq, numeric, short_exact; `correct` is always a boolean) or `model` (free_text; `correct` null until the model grades it, then a boolean, with `graded_at`). `question_kind` is copied from the question. `answered_at` is event time (UTC); `day` is the student's local date, computed by the query (see Time) |
| `MasteryChange` | `id`, `from`, `to`, `at`, `reason`, `score`, `distinct_questions`, `distinct_days`, `spread_met`, `cooldown_until`, `seq` | One per status change; `from` is read from the concept as the change is written. `score` to `spread_met` record the ladder's inputs at the time of the change; `cooldown_until` is a datetime or null (the end of the post-slip cooldown) |
| `Material` | `id`, `title`, `source`, `added_at` | A syllabus, chapter or notes the concepts came from |
| `Subject` | `id`, `name`, `created_at` | A grouping of concepts inside the store (#59): a course, a language, a topic area. One sign-in and one file hold every subject; see Subjects |

## Time

- Every timestamp is passed from Rust as UTC RFC 3339 with a `Z` (`2026-12-01T09:00:00Z`) and
  stored as a Cypher `datetime`. Queries never read the clock: none calls `datetime()` (or any
  other function) without an argument, and a test enforces it. `meta_init` takes `$now` too.
  `time::now_utc()` gives the current time in that form.
- `Query::run` checks the time parameters a query uses before running it: `$now`, `$at` and
  `$answered_at` must be present and UTC; `$cooldown_until` is the same when not null; `$day` must
  be an ISO date. A null, offset (`+05:30`), naive or malformed value is `Error::BadTimestamp` /
  `Error::BadDay`, and nothing is written.
- **Every parameter inside a temporal call is checked, whatever its name.**
  `Query::temporal_params` finds each `$param` anywhere inside a call to `datetime`,
  `localdatetime`, `date`, `time`, `localtime` or `duration` (also `datetime.fromepoch(...)` and
  the like), including map arguments and nested expressions, ignoring comments and string
  literals. The whole argument of `datetime(...)` is checked as a UTC timestamp, the whole
  argument of `date(...)` as a day, and `$timezone` (`queries::TIMEZONE_PARAMS`) as a zone. Any
  other form (`datetime({datetime: $x})`, `datetime({epochSeconds: $x})`,
  `datetime(coalesce($x, ...))`, `localdatetime($x)`, `time($x)`) cannot be checked, so `run`
  refuses the query with `Error::UncheckedTimeParam` before it reaches Relate. A backtick-quoted
  function name (`` `datetime`($x) ``) is a call like any other. A test also checks,
  independently, that every parameter named like a time (`*_at`, `*_until`, `at`, `now`, `day`,
  `timezone`) is on a checked list.
- **What is and is not guaranteed.** The scan sees parameters written inside a temporal call. It
  cannot see one that reaches the call through a variable (`WITH $w AS w RETURN datetime(w)`,
  `UNWIND $rows AS r ... datetime(r.at)`), so `run` does not refuse such text on its own. For the
  registered queries a test closes that gap: every temporal call's argument
  (`Query::temporal_calls`) must be a literal, a `$param`, a property of a node the query MATCHes
  (a stored value such as `meta.timezone`), or a map, argument list or temporal call made only of
  those. A new query in `queries/` that passes anything else (a variable, an UNWIND row,
  `toString($x)`) fails that test. A `Query` built at run time from other text gets only the scan.
- **The one accepted form** is `YYYY-MM-DDTHH:MM:SSZ`, optionally with 1 to 9 fractional digits
  (`2026-12-01T09:00:00.25Z`), on a real date, seconds 00 to 59, year 1900 to 9998
  (`time::check_utc`). Relate would also take `T09:00Z` (no seconds), a leap second `T23:59:60Z`
  (stored as `:60`, while jiff reads it as `:59`), the basic form `20261201T090000Z`, more than 9
  fractional digits (truncated), signed or 5-digit years, and years like 0000 whose local day in
  some zones is not `YYYY-MM-DD` (Relate and jiff then format it differently); all of these are
  refused. A space or a lowercase `t`/`z`, which Relate rejects, is refused in Rust. A `$day` must
  be in 1899 to 9999.
- The Cypher also refuses nulls (`WHERE $now IS NOT NULL` and so on, returning zero rows), so a
  caller that skips the Rust check still cannot store a null time.
- `Meta.timezone` is the student's IANA zone. It must be a zone both jiff and Relate know:
  `schema::apply` evaluates it in Relate (`meta_check_timezone`) before a new store records it,
  and again for the zone an existing store holds, and refuses with `Error::BadTimezone`
  otherwise (jiff accepts `Factory` and `posixrules`, which Relate rejects, so every answer in
  such a store would fail).
- An answer's `day` is the student's local date, computed **by the answer query itself** from
  `$answered_at` and `Meta.timezone`
  (`toString(date(datetime({datetime: datetime($answered_at), timezone: meta.timezone})))`), so it
  is always tied to `answered_at`: no caller passes a day, and a `$day` passed anyway is ignored.
  **The stored `Answer.day` (Relate's tz data) is the source of truth.**
  `time::local_day(answered_at, timezone)` (jiff's bundled tz data) is *not* the same computation:
  the two tz databases are different releases, and a sweep of all 599 jiff zones found 253
  disagreeing instants in 24 zones (for example America/Vancouver, Edmonton, Winnipeg and
  Canada/* at 2026-11-02T05:00-07:00Z, and Africa/Casablanca around 2026-09-20). Nothing in Rust
  recomputes or compares `Answer.day` with jiff for anything load-bearing; `local_day` is for
  display only. Late-evening answers in Kolkata land on the next UTC day, so the stored `day`,
  not the UTC date of `answered_at`, is what "distinct days" counts. **For T2.2:** count distinct
  days from the stored `Answer.day` values (`questions_evidence` returns them), never by
  recomputing days in Rust.

## Ordering

`Answer.seq` and `MasteryChange.seq` come from one counter on the Meta node, incremented in the
same statement that creates the node, so they are strictly increasing and unique even when
timestamps tie. History queries (`list_answers`, `concept_history`) order by `seq`.

## Relationships

| Pattern | Meaning |
|---|---|
| `(:Concept)-[:REQUIRES]->(:Concept)` | The target is a prerequisite of the source. `create_requires` refuses self-loops and cycles of any length; `delete_requires` removes one. Written through `graph` (see Concept-graph writes) so `dependents` stays current |
| `(:Question)-[:TESTS]->(:Concept)` | The question is evidence for that concept |
| `(:Question)-[:HAS_KEY]->(:AnswerKey)` | The question's key. Only the four `questions_create_*` queries, `submit_answer`, `record_answer` and `read_question_key` mention it, only the last three return key fields (`key_*` columns), and only after an answer exists; a test runs every read and checks no returned value holds a key |
| `(:Answer)-[:ANSWERS]->(:Question)` | An answer to that question |
| `(:MasteryChange)-[:OF]->(:Concept)` | The concept whose status changed |
| `(:MasteryChange)-[:EVIDENCE]->(:Answer)` | The answers that caused the change (zero or more); only answers to questions that test the same concept are linked |
| `(:Concept)-[:FROM_MATERIAL]->(:Material)` | The concept was extracted from that material |
| `(:Concept)-[:IN_SUBJECT]->(:Subject)` | The one subject the concept belongs to (#59; direction mirrors `FROM_MATERIAL`). Every concept has exactly one once a store is migrated/opened writable; a retired concept keeps its edge |

## Schema

| Statement | Kind |
|---|---|
| `schema_meta_key_unique` | Uniqueness constraint on `Meta.key` |
| `schema_graph_clock_key_unique` | Uniqueness constraint on `GraphClock.key` |
| `schema_concept_id_unique`, `schema_question_id_unique`, `schema_answer_id_unique`, `schema_mastery_change_id_unique`, `schema_material_id_unique`, `schema_subject_id_unique` | Uniqueness constraints on `id`; each owns the range index used for id lookups |
| `schema_concept_status_index` | Range index on `Concept.status` |
| `schema_answer_answered_at_index` | Range index on `Answer.answered_at` |
| `schema_concept_fulltext` | Full-text index `concept_text` on `Concept.name`, `Concept.description` (the keyword half of search and of `recall`) |
| `vector_concept_index` | Vector index `concept_embedding` on `Concept.embedding`, `$dim` and `$metric` from the stored Meta node. Not in `SCHEMA`: `schema::apply` runs it after `meta_init` (see Embeddings and search) |

## Rules for queries

- Variable-length walks are bounded to `*1..12` (or `*0..12`), with two narrow exemptions: the
  cycle check in `create_requires` is an unbounded `EXISTS { MATCH p = shortestPath((b)-[:REQUIRES*1..]->(a)) RETURN p }`,
  and `audit_dependents` (see Dependents) uses the same form as a reachability test. Each is
  marked `// walk-exempt: ...` on its line. A test allows that marker only in those two queries,
  only on an unbounded walk inside `EXISTS` and `shortestPath(`, and fails on any other use. Why `shortestPath`: a plain `EXISTS { (b)-[:REQUIRES*1..]->(a) }` is unbounded too, but when
  there is no path (the usual case for a valid edge) Relate enumerates paths, which took 30 s on
  a 4 x 13 diamond DAG. `shortestPath` is a search with a visited set and takes microseconds there.
  Counting or listing over a bounded walk also enumerates paths (see `spike/SPIKE.md`).
- **Transitive walks are driven from Rust, one layer at a time** (`graph_walk::walk`), except
  `recall`, whose bounded walk (at most 4 hops) is unrolled into one single-hop `CALL` layer per
  hop inside its one statement, with the same visited set (see Recall). A single
  `*1..N` query that lists reachable concepts costs one row per path: 10 s for a 4 wide x 9 layer
  DAG where every concept requires every concept in the next layer, and a depth cap only hides the
  cost by silently dropping everything deeper. `prerequisite_layer` returns the direct
  prerequisites of a list of ids (`$frontier`); Rust keeps a visited set, so each concept is
  expanded once, the cost is polynomial in the reachable subgraph and there is no depth limit.
  `dependent_layer` is the same query the other way (`graph_walk::concept_dependents`: what rests
  on a concept). Each `Reached` carries `via`, the concept one step nearer the root through which
  it was first reached (smallest id on ties), so following `via` back gives a shortest path such
  as "Ratios -> rests on -> Fractions".
- **Layer queries seek the `Concept.id` index**: `UNWIND $frontier AS fid MATCH (c:Concept {id: fid})-[:REQUIRES]->...`.
  The T1.1 form, `MATCH (c)-[:REQUIRES]->(p) WHERE c.id IN $frontier`, planned as an `Expand`
  over every `REQUIRES` edge with a filter (EXPLAIN shows no index), so each layer cost
  O(concepts); the UNWIND form plans as `NodeByLabelSeek RANGE INDEX c:Concept(id)` per id, so a
  layer costs O(frontier). See Dependents for the numbers.
- `dependents` is stored on each concept and recomputed when the concept graph changes, not on every
  answer (see Dependents).
- Writes that create nodes by id use `MERGE … ON CREATE SET` where a retry from the chat should be
  harmless (`create_concept`, `create_material`, `create_requires`, `link_concept_material`), and
  `CREATE` where a repeat is a bug (`questions_create_*`, `submit_answer`, `record_answer`,
  `record_mastery_change`),
  so the uniqueness constraint reports it. `create_concept` keeps the existing fields on a repeat;
  `update_concept` is how a name or description is corrected (it never touches status or the
  ladder fields, and returns no row for an unknown id).
- **Guarded writes return zero rows when refused**, and write nothing, and **`Query::run` turns
  zero rows from any write into `Error::NotApplied { query }`**, so a refusal is never a silent
  `Ok`. A write is any query whose code uses `CREATE`, `MERGE`, `SET`, `DELETE` or `REMOVE` as a
  clause, other than schema DDL (`Query::is_write`; a test pins the list), so a new write gets this
  without being registered anywhere. `run_applied` does the same for reads that must find a row.
  Callers that need the reason (`graph.rs` for refused edges, `grade::create_question`) match on
  `NotApplied` and then look. The guards: `submit_answer` and `record_answer` (see Questions and
  grading); `record_mastery_change` refuses an unknown concept, a `$to` that is not one of
  the six statuses, and null time or ladder fields, and it returns `linked`, the number of
  evidence answers linked (only Keystone-graded answers to a question testing that concept); `mastery_touch_timestamps`
  refuses an unknown concept, null parameters and non-boolean flags, and updates each timestamp monotonically (never backward); `mastery_set_review_interval` refuses an unknown concept, a null or non-integer interval, or an interval outside `1..=36_500`; `update_concept`
  refuses an unknown id and null fields; `create_requires` refuses missing concepts, self-loops and
  cycles; `delete_requires` returns no row when the edge is not there; `set_dependents` returns
  how many concepts it updated and `graph` refuses (and rolls back) unless that is all of them;
  all writes that take a time refuse null.
- Answer keys never leave through a read: see `AnswerKey` above.
- **Retired concepts and the effective graph.** A concept with `retired_at` set, and every
  `REQUIRES` edge touching it, does not count. Read queries filter `retired_at IS NULL` on the
  concept (and on prerequisite/dependent endpoints where edges are followed): `list_concepts`,
  `list_requires`, `list_questions`, `list_answers`, `mastery_timeline`, `next_to_study`,
  `next_to_study_projected`, `due_for_review`, `load_bearing`, `at_risk`, `prerequisite_layer`,
  `dependent_layer`, `why`, `read_concept` (its prerequisite/dependent lists), `recall` (hits,
  walk layers and the max-dependents normaliser), `vector_search_nearest`, `vector_search_keyword`
  and `duplicate_vector_state`. So the dashboard panels and graph view, which are built from the
  list queries and the study functions, never list a retired concept. Held back deliberately, for
  audit and history, not filtered: `read_concept` and `why` for the concept itself (a retired
  concept can still be inspected by id), `concept_history`, `questions_evidence` (the ladder's
  evidence for one concept, so `why` on a retired concept still reports its historical gates) and
  `get_question` (a retired topic's question stays readable by id and says so). Mutation queries
  refuse a retired endpoint: `create_requires`, `link_related`, `link_concept_material` and the
  four `questions_create_*`, and `submit_answer`/`record_answer` refuse a question testing a
  retired concept. `delete_requires` is unguarded on purpose (unlinking a stored edge of a retired
  concept is cleanup), and `list_requires_all` shows every stored edge for `merge_concepts`.

## Questions and grading

`src/grade.rs` is the write path for questions and answers. A question tests one concept and its
key is fixed when it is created; no query changes a key.

| Kind | Created by | Key (`AnswerKey`) | An answer is correct when |
|---|---|---|---|
| `mcq` | `questions_create_mcq` | `choice`: one option id | trimmed and lower-cased, it equals `choice` |
| `numeric` | `questions_create_numeric` | `value`, `tolerance` (floats) | tolerance 0: `answer = value`; otherwise `abs(answer - value) <= tolerance + eps * (abs(answer) + abs(value) + tolerance)`, `eps` = 2^-52 |
| `short_exact` | `questions_create_short_exact` | `accepted` (as written), `normalized`, `case_sensitive` | normalised, it is in `normalized` |
| `free_text` | `questions_create_free_text` | `rubric` | the model says so (`questions_grade_free_text`); never mastery evidence |

- **Multiple choice.** Options are stored on the question as two lists in the same order,
  `choice_ids` (what the student answers with) and `choices` (the texts); `get_question` returns
  both. Ids are 1 to 32 characters of `a-z`, `0-9`, `-`, `_` and unique; there are at least two
  options; the key is one of the ids (one correct option). An answer is trimmed and lower-cased
  with ASCII rules only; a non-ASCII answer is refused (Unicode lower-casing would turn the
  Kelvin sign U+212A into `k`). Anything that is not then an option id (including the option's
  text) is refused with
  `Error::BadAnswer` and nothing is recorded, so the chat can map "the second one" to `b` and try
  again.
- **Numeric.** The key value and tolerance must be finite and the tolerance `>= 0` (Rust refuses
  NaN and infinities with `Error::BadQuestion`; the Cypher guard `abs(x) <= max float` is false
  for both, so the query refuses them too). The tolerance is absolute and inclusive.
  **Tolerance 0 means exact equality** of the two floats (the answer parsed from its decimal
  text, the key as stored), at any magnitude: 123456789012345 does not accept 123456789012346.
  With a tolerance, a decimal boundary is not exact in binary (`abs(2.6 - 2.5)` is
  `0.10000000000000009`), so the comparison adds a rounding allowance of one machine epsilon
  (2^-52) times `abs(answer) + abs(value) + tolerance`. That bounds the error the
  decimal-to-binary conversion of the three numbers (half an ulp each) and the subtraction can
  introduce. Precisely, when the answer and key are close, the allowance is about
  `2 * 2^-52 * m` for the magnitude `m`, which is **2 to 4 ulps of `m`** (an ulp of `m` is
  between `2^-53 * m` and `2^-52 * m`): an answer that far beyond the tolerance is accepted even
  when no rounding happened. So 2.6 and 2.4 are right for 2.5 +/- 0.1 and 2.6000001 is not;
  1e15 +/- 1 accepts 1e15 + 1 but not 1e15 + 2; 1e15 +/- 0.001 accepts 1000000000000000.25 (2 ulps
  of 0.125) but not .5; 1e6 +/- 1e-300 accepts 1000000.0000000001. The allowance is summed term by
  term (each term finite) and used only when the widened bound is finite, and an infinite
  difference is wrong, so at the edge of the float range nothing overflows into a match (key
  f64::MAX +/- 1 rejects -f64::MAX). An answer must be a plain number (`42`, `-0.5`, `.5`, `6.02e23`, surrounding
  spaces allowed): units, thousands separators, fractions, `NaN`, `inf` and overflowing values
  (`1e999`) are refused with `Error::BadAnswer`, nothing recorded.
- **Short exact.** `grade::normalize_short` applies Unicode NFC (so a precomposed `café` and
  `cafe` + combining acute match), trims, collapses every run of whitespace to one space and,
  unless the question is `case_sensitive`, lower-cases with Rust's `to_lowercase` (then NFC
  again). That is lower-casing, not full case folding: `ß` stays `ß`, so `STRASSE` does not match
  `Straße` (but `STRAẞE` does, `ẞ` lower-casing to `ß`), and `İ` (dotted capital I) becomes `i` +
  combining dot above, so `İstanbul` does not match `istanbul`. Nothing else is folded:
  punctuation, accents and missing spaces count (`photosynthesis.` and `lightreaction` are wrong).
  Case-insensitive is the default for words; `case_sensitive` is for answers where case carries
  meaning (`Co` cobalt, `CO` carbon monoxide). A question may accept several answers. The key
  keeps the accepted answers as written (shown on reveal) and their normalised forms (matched).
  `submit_answer` receives both normalisations of the answer (`$exact`, `$folded`) and the key's
  flag picks one, so Rust never reads the key. An empty answer is refused.
- **Grading happens in the store.** `submit_answer` reads the key, computes `correct` and creates
  the `Answer` in one statement, and returns the key (`key_*` columns) in the same row, after the
  write. Rust parses the answer for its kind first (option id, number, normalised text). The
  statement refuses (no row, `NotApplied`) an unknown or free-text question, a null time or
  verbatim, and a missing or invalid parsed answer, and it writes only when `correct` is not null,
  so **a Keystone-graded answer always carries a result**. `grader`, `question_kind` and `day`
  are computed by the statement; a caller cannot pass them.
- **`grade::submit_answer` is the only supported entry point.** The statement cannot check that
  the parsed answer it is given (`$choice`, `$number`, `$exact`, `$folded`) was parsed from
  `$verbatim`; only `grade.rs` guarantees that. Running `submit_answer` by name
  (`queries::run`) or through the constant with hand-made parameters can store a verbatim that
  does not match its grade, so no tool or other module should do it.
- **Key and transactions.** With no transaction open, the statement commits on its own before
  `grade::submit_answer` returns the key. Inside a caller's transaction (`Connection::begin`), the
  key is returned before the caller commits; if the caller then rolls back, the question still has
  no answer but the caller has seen its key. This is accepted: a caller that joins a transaction
  must not show the key until its commit succeeds.
- **Ids.** Question and answer ids are 1 to 64 characters of `a-z`, `0-9`, `-`, `_`, starting
  with a letter or digit (the student-id charset; `grade::check_id`, `Error::BadId`), and the
  create and answer queries refuse a null or empty `$id` on their own.
- **Key visibility.** "After an answer has been submitted" means: this question has at least one
  `Answer` in this store (one store is one student, so any answer is this student's), right or
  wrong. A refused answer (`BadAnswer`) is not an answer and reveals nothing. `submit_answer` and
  `record_answer` return the key with the result; `read_question_key` (and `grade::reveal_key`)
  returns no row (`Error::KeyHidden`) while the question has no answer. `get_question` never
  returns a key column.
- **Free text is weaker evidence.** `record_answer` is the only query that writes grader `model`,
  and it accepts only `free_text` questions. It stores the answer with `correct` null and returns
  the rubric (the rubric is the question's key, so it too is hidden until an answer exists). The
  model then grades it once with `questions_grade_free_text` (sets `correct` and `graded_at`; a
  second grade, or a grade on a Keystone-graded answer, is refused). Its `correct` is kept in the
  answer log (`list_answers`) but is **never mastery evidence**: `record_mastery_change` links only
  answers with grader `keystone`, and `questions_evidence` (the ladder's input, T2.2) lists only
  those, so a free-text answer cannot promote a concept, on its own or alongside others.

| Call | Does |
|---|---|
| `create_question(conn, &NewQuestion, now)` | Checks and creates a question with its key (`Error::BadQuestion`, `Error::UnknownConcept`) |
| `get_question(conn, id)` | The question without its key (`Error::UnknownQuestion`) |
| `submit_answer(conn, question_id, answer_id, verbatim, answered_at)` | Grades (or, for free text, records ungraded) and returns `Submitted` with the key; `Error::BadAnswer` records nothing |
| `grade_free_text(conn, answer_id, correct, now)` | The model's grade for a free-text answer, once |
| `reveal_key(conn, question_id)` | The key of an answered question (`Error::KeyHidden` before) |

## Mastery ladder

`src/mastery.rs` computes and records concept mastery strictly from stored Keystone-graded evidence (`questions_evidence`, `grader = 'keystone'`). Model-graded (`free_text`) answers never count as evidence and never trigger a mastery change or slip.

- **Statuses.** `not_started` -> `seen` -> `practising` -> `mastered`, plus `slipped` and `due`. At most one rung is gained per Keystone-graded answer (`not_started` -> `seen` -> `practising` -> `mastered`).
- **Evidence metrics.** Over **correct** Keystone-graded answers for the concept:
  - `distinct_questions`: distinct `question_id` values.
  - `distinct_days`: distinct stored `Answer.day` strings (never recomputed in Rust via `jiff::local_day`).
  - `slips`: count of `MasteryChange` nodes for this concept with `to = 'slipped'` (including the new slip when `mastered` or `due` slips).
  - `score = distinct_days * 1 + distinct_questions * 2 - slips * 3`.
- **Gates for `mastered`.** All of:
  - `score >= 8` (`MASTERED_SCORE`).
  - `distinct_questions >= 2` (`MIN_DISTINCT_QUESTIONS`).
  - `distinct_days >= 3` (`MIN_DISTINCT_DAYS`).
  - `spread_met`: correct Keystone-graded answers (with `answered_at <= eval_ts`) span `concept_span_secs > 0` seconds and either `concept_span_secs >= 14 * 86_400` (`SPREAD_CAP_DAYS`) or `concept_span_secs * 10 >= subject_span_secs * 3` in exact `i128` rational arithmetic, where `subject_span_secs` is measured from `mastery_subject_start` **for the concept's own subject** (the earliest `Answer.answered_at` among answers to questions testing a live, non-retired concept in that subject; a concept with no `IN_SUBJECT` edge yet on a read-only-opened pre-subject store falls back to the earliest live answer store-wide) to `eval_ts` (`at` for `evaluate_concept`, or `max(trigger.answered_at, max(evidence.answered_at))` when evaluating after an answer so backdated answers evaluate consistently against all stored evidence). A subject started later is never penalised for another subject's age (see Subjects).
  - `!in_cooldown`: `eval_ts >= cooldown_until`, where effective `cooldown_until` is `max(max(non-null MasteryChange.cooldown_until), Concept.slipped_at + 48 hours)` (the exact max over all stored `MasteryChange.cooldown_until` values and `Concept.slipped_at + 48h`).
- **Transitions and timestamps.**
  - `not_started`: correct -> `seen`; wrong -> stays `not_started`.
  - `seen`: correct with `score >= 3` (`PRACTISING_SCORE`) -> `practising`; otherwise stays `seen`.
  - `practising`: correct with `score >= 8`, `gates_met`, and `!in_cooldown` -> `mastered`; otherwise stays `practising`.
  - `mastered`: correct -> stays `mastered` (updates `last_correct_at`, no `MasteryChange`); wrong -> `slipped` **only when it is the newest Keystone answer on the concept** (by `(answered_at, seq)`) (`cooldown_until = answered_at + 48h`, sets `slipped_at`, links `[trigger_answer_id]`); an older backdated wrong answer leaves `mastered` intact.
  - `due`: correct with `score >= 8`, `gates_met`, and `!in_cooldown` -> `mastered` (sets `last_correct_at` and `mastered_at`); wrong -> `slipped` under the same newest-answer-wins rule as `mastered` -> `slipped`.
  - `slipped`: correct -> updates `last_correct_at`, and if `score >= 8`, `gates_met`, and `!in_cooldown` moves to `mastered` (`cooldown_until: null`, sets `mastered_at`); wrong -> stays `slipped` (no `MasteryChange`), updates `slipped_at` monotonically (never shrinking `slipped_at` or `cooldown_until` on an older wrong answer).
  - Promotions (`-> seen`, `-> practising`, `-> mastered`) link all correct Keystone-graded answer ids for the concept as `:EVIDENCE`; slips (`-> slipped`) link `[trigger_answer_id]`. `mastery_touch_timestamps` updates `Concept.last_correct_at`, `mastered_at`, and `slipped_at` monotonically (never moving a stored timestamp backward) inside the same transaction as `record_mastery_change`. Non-evidence answers look up `Answer.answered_at` via `mastery_answer_timestamp` (`Error::BadValue` if unknown) and return `transition: None`.
- **Transactions and key visibility.** With no transaction open (`!conn.in_transaction()`), `evaluate_after_answer` and `submit_and_evaluate` run in their own transaction, retry up to `graph::MAX_ATTEMPTS` (5) times on `relate::Error::Conflict`, and roll back on error (`submit_and_evaluate` never returns a key if rolled back). Inside a caller's transaction (`conn.in_transaction()`), they join that transaction (`submit_and_evaluate` returns `SubmittedWithMastery` with the key before the caller commits, matching `grade::submit_answer`, so the caller must not show the key until its commit succeeds) and any failure rolls back the caller's entire transaction, returning `Error::RolledBack`.

| Call | Does |
|---|---|
| `decide(...)` | Pure state-machine and gate decision for one newly graded Keystone answer |
| `evaluate_concept(conn, concept_id, at)` | Read-only gate and score `LadderReport` at UTC timestamp `at` |
| `evaluate_after_answer(conn, concept_id, answer_id, change_id)` | Transactionally evaluates a recorded answer, updating timestamps, review intervals, and writing `MasteryChange` on transition |
| `submit_and_evaluate(conn, question_id, answer_id, verbatim, answered_at, change_id)` | Atomically grades/records an answer and evaluates the ladder in one transaction (skips mastery for `Grader::Model`) |
| `list_due_for_review(conn, now)` | Read-only list of `mastered` concepts whose review interval has elapsed as of `now`, ordered by overdue time descending then id |
| `apply_due_reviews(conn, now, change_id_for)` | Transactionally transitions due `mastered` concepts to `due` with `evidence: []`, idempotently |

### Forgetting and review intervals

Review scheduling tracks when a `mastered` concept needs a refresher without running a background timer:

- **Interval and anchor.** Every `Concept` starts with `review_interval_days = 3` (`INITIAL_REVIEW_INTERVAL_DAYS`) and is capped at `36_500` days (`MAX_REVIEW_INTERVAL_DAYS`, so `interval * 86_400` never overflows). The review anchor is `last_correct_at`, falling back to `mastered_at` when `last_correct_at` is null. For concepts in `mastered` or `due` with an anchor, `due_at = anchor + review_interval_days * 86_400s` (`None` for all other statuses).
- **Detecting due concepts (`due_for_review`, `list_due_for_review`).** Read-only (works on `schema::open_read_only`). Queries `mastered` concepts with a non-null anchor whose elapsed time `duration.inSeconds(anchor, datetime($now)).seconds >= review_interval_days * 86_400`, ordered by overdue elapsed time `(elapsed_secs - review_interval_days * 86_400)` descending and `c.id` ascending on ties. (To keep `tests/it/guards.rs::every_temporal_call_argument_in_a_registered_query_is_checkable` happy, the query branches on `c.last_correct_at IS NOT NULL` rather than passing `coalesce(...)` inside `duration.inSeconds`.)
- **Applying `mastered` -> `due` (`apply_due_reviews`).** Runs inside one transaction (`in_tx`, retrying write conflicts up to `graph::MAX_ATTEMPTS` and rolling back joined transactions with `Error::RolledBack` on error). For each due concept returned by `list_due_for_review(conn, now)`, evaluates current ladder metrics at `now` (`evaluate_concept`) and writes a `MasteryChange` (`mastered` -> `due`, `evidence: []`, `cooldown_until: null`, reason naming the elapsed interval). Re-running at the same or a later timestamp is a no-op (`vec![]`) because `status` is now `due`.
- **Doubling on-time reviews, keeping late reviews, and resetting on slip.**
  - Answering **correctly** while `mastered` on the newest Keystone answer strictly after the prior anchor and strictly before `due_at` (`anchor < answered_at < anchor + review_interval_days * 86_400s`) doubles `review_interval_days` (capped at `MAX_REVIEW_INTERVAL_DAYS`) via `mastery_set_review_interval` inside the evaluation transaction. Same-timestamp (`answered_at == anchor`) and backdated (`answered_at < anchor`) answers never inflate the interval.
  - Answering **correctly** at or after `due_at` while still `mastered`, or recovering `due` -> `mastered`, counts as a late review: `review_interval_days` is kept unchanged (not doubled); the next on-time review while `mastered` doubles from there.
  - Slipping (`mastered` -> `slipped` or `due` -> `slipped`) resets `review_interval_days` back to `3` (`INITIAL_REVIEW_INTERVAL_DAYS`) inside the transaction.

## Study order and why

`src/study.rs` implements read-only study recommendation (`study::next_to_study`) and mastery/blocker inspection (`study::why`). Both functions work on `schema::open_read_only`, validate `now` with `time::check_utc`, and never mutate the graph or award mastery.

- **Frontier (`queries/next_to_study.cypher`).** Parameter-free read query runnable directly in the `relate` CLI. Selects every `Concept` `c` with `c.status <> 'mastered'` whose direct prerequisites all have `status = 'mastered'`, attaches Keystone-graded answers (`a.grader = 'keystone'`, ignoring `model`-graded free-text answers) to compute `last_practiced_at = max(a.answered_at)` and `evidence_count = count(DISTINCT a)`, and orders by:
  1. `CASE c.status WHEN 'slipped' THEN 0 WHEN 'due' THEN 1 ELSE 2 END ASC` (`slipped`, then `due`, then `not_started` / `seen` / `practising`)
  2. `c.dependents DESC`
  3. `CASE WHEN last_practiced_at IS NULL THEN 1 ELSE 0 END ASC, last_practiced_at ASC` (practiced longest ago first, then never-practiced)
  4. `c.id ASC`
- **Path explanations (`study::next_to_study`).** Validates `now`, runs `next_to_study.cypher`, truncates to `limit` (`limit == 0` returns empty after validating `now`), and computes `days_since_last_practice = (now_ts - last_practiced_ts).as_secs().max(0).div_euclid(86_400)`. For each frontier concept, `graph_walk::concept_dependents` finds all transitive dependents in polynomial time, picks the representative dependent maximizing `(depth, dependents, Reverse(id))` (using `list_dependents` once), and walks `Reached.via` back to the frontier concept to build `rests_on_path` (`[dep_name, ..., item_name]`, empty for leaves) and `explanation` (e.g. `"Ratios → rests on → Fractions, shown once, 6 days ago"` or `"Leaf, not started, no answers yet"`).
- **Concept inspection (`queries/why.cypher`, `study::why`).** Takes `$id`, aggregates `prerequisites` and `required_by` before matching `Answer` (`count(DISTINCT a)`) so multi-edge concepts never suffer Cartesian product inflation of `evidence_count`, and never touches `AnswerKey`. Returns `Error::UnknownConcept` if missing, evaluates `mastery::evaluate_concept(conn, concept_id, now)` to build `GateChecklist` (`distinct_days`, `distinct_questions`, `spread`, `score`, `cooldown` with both current and required values), and walks `graph_walk::concept_prerequisites` at arbitrary depth (plus one `prerequisite_layer` lookup over `blocking` to identify unmastered frontier roots accurately across diamond shortcuts) to produce `prerequisites`, `blocking`, and `blocking_chains` (`[concept_id, ..., root_id]`).

| Call | Does |
|---|---|
| `next_to_study(conn, now, limit)` | Read-only ranked frontier `StudyItem` list with `rests_on_path` and `explanation` |
| `why(conn, concept_id, now)` | Read-only `WhyReport` with `GateChecklist`, `prerequisites`, `blocking`, and `blocking_chains` |

## At risk and load-bearing warnings

`src/study.rs` also implements read-only warnings (`study::at_risk` and `study::load_bearing_warnings`). Both work on `schema::open_read_only` and never mutate the store.

- **At-risk concepts (`queries/at_risk.cypher`, `study::at_risk`).** A `mastered` concept is at risk whenever any transitive prerequisite has status `slipped`.
  - `queries/at_risk.cypher` is a parameter-free read query runnable directly in the `relate` CLI (`MATCH (s:Concept {status: 'slipped'})<-[:REQUIRES*1..12]-(m:Concept {status: 'mastered'})`, `RETURN DISTINCT ... ORDER BY m.dependents DESC, m.id, s.id`), starting from `slipped` and ordering by boundary node properties so Relate uses `FrontierNfa`, bounded to depth 12 for direct Cypher use.
  - `study::at_risk(conn)` has no depth cap and stays polynomial on dense diamond DAGs: it reads `list_concepts` once for stored `name`, `status`, and `dependents`, loads `slipped_at` from `load_bearing` once when any `slipped` concept has `dependents > 0` (falling back to `read_concept` only if a `slipped` concept with `mastered` dependents is missing from `load_bearing`), walks each slipped concept's transitive dependents via `graph_walk::concept_dependents`, keeps only dependents with `status == Status::Mastered`, and reconstructs each `SlippedCause.path` as the shortest chain of concept ids `[mastered_id, ..., slipped_id]` using `Reached.via` (matching `WhyReport::blocking_chains`, with cycle guard `deps.len() + 1`). Causes are grouped per `AtRiskConcept`, with `slipped_prerequisites` ordered by `(depth ASC, id ASC)` and concepts ordered by `(dependents DESC, id ASC)`.
- **Load-bearing warnings (`queries/load_bearing.cypher`, `study::load_bearing_warnings`).** `queries/load_bearing.cypher` is an O(concepts) zero-walk query using stored `Concept.dependents`: it selects concepts with `c.dependents > 0 AND c.status IN ['slipped', 'due']`, ordered by `c.dependents DESC, c.id`. `study::load_bearing_warnings(conn)` formats `LoadBearingWarning.message` with `concept` when `dependents == 1` and `concepts` otherwise:
  - `slipped`: `"{name} holds up {dependents} {noun} and is slipping."` (e.g. `"Fractions holds up 6 concepts and is slipping."`)
  - `due`: `"{name} holds up {dependents} {noun} and is due for review."`

| Call | Does |
|---|---|
| `at_risk(conn)` | Read-only `AtRiskConcept` list of `mastered` concepts with transitive `slipped` prerequisites and shortest `[mastered_id, ..., slipped_id]` chains |
| `load_bearing_warnings(conn)` | Read-only `LoadBearingWarning` list for `slipped` or `due` concepts with stored `dependents > 0` |

## Subjects

A store holds one student and, inside that one file, one or more **subjects** (`:Subject`
nodes: `id`, `name`, `created_at`), so a student can study several subjects through one
sign-in and keep them apart. Every concept belongs to exactly one subject through
`(:Concept)-[:IN_SUBJECT]->(:Subject)` (the same direction as `FROM_MATERIAL`); that is the
invariant once a store has subjects, and a retired concept keeps its edge for history while
counting in no subject's live counts.

- **Identity.** Subjects are found or created by normalised name: trimmed, runs of
  whitespace collapsed to one space, matched case-insensitively; the stored name keeps the
  first-seen case. The id is derived from the name (`graph::subject_slug`): lower-case ASCII
  letters and digits, every other run collapsed to one `-`, trimmed, at most 64 characters
  (`"subject"` when nothing survives), with `-2`, `-3`, … appended while a subject of a
  *different* name holds the slug. `add_subject` (tool) and `graph::add_subject` do this;
  `add_concepts` with a `subject` name does the same find-or-create inside its transaction,
  and one call's concepts all share that one subject (a batch spanning subjects is two
  calls). Re-adding an existing (or retired, hence restored) concept under a different
  subject is refused (`cross_subject`): a concept keeps the subject it was added to.
- **Omitted subject.** `add_concepts` without a subject resolves as follows: no subjects in
  the store yet — a default subject is created, named from the first material (in concept,
  then material order) the call's concepts link to, else `First subject`; exactly one
  subject — that one; several — the call is refused (`invalid_input`, `SubjectRequired`
  naming them) and writes nothing, so topics never land in the wrong subject by accident.
  The assistant is told to pass the name when starting a new subject.
- **Edges never cross subjects — except related links.** A prerequisite must be in the same
  subject as the concept that requires it: `create_requires` checks before writing (a
  cross-subject edge closes no cycle, so the guarded query alone would create it) and
  refuses with `cross_subject`. `merge_concepts` across subjects is refused the same way
  (the target keeps its subject, so the source's concepts must not move), while
  `link_concepts` (`RELATED_TO`) across subjects is allowed: it is an explicit association
  with no frontier, mastery or spread effect. Materials are not subject-owned: a concept in
  any subject may link any material. Merge deletes the source's `IN_SUBJECT` edge explicitly
  before its plain node delete, so the delete still refuses on any other unmoved edge kind.
- **Spread is per subject.** `mastery_subject_start` takes `$subject_id` (null: every
  subject) and the ladder passes the evaluated concept's own subject id, so
  `subject_span_secs`/`required_span_secs` measure from that subject's first live answer.
  A subject started two months after another masters on the same 3-day spread as day one
  instead of waiting out the other subject's 14-day cap. On a pre-subject store opened
  read-only (no `IN_SUBJECT` edges) the concept has no subject and the start falls back to
  the earliest live answer store-wide — the pre-#59 behaviour. Retired concepts never
  anchor their subject's start either, so a retired concept's historical gates (as `why`
  reports them) are measured against its subject's *live* start — and read span 0, with
  `spread_met` following from its own span alone, when the subject has no live answers.
- **Filtering.** The study queries take `$subject_id` (null: all subjects, the default) and
  return `subject_id`/`subject_name`: `next_to_study`, `next_to_study_projected`,
  `due_for_review`, plus `subject_id`/`subject_name` columns on `list_concepts`,
  `list_dependents`, `load_bearing` and `why` (which `study::at_risk` reads to filter in
  Rust; the bounded `at_risk` CLI query stays unfiltered, since its subject columns slowed
  its planner noticeably and Rust never uses it).
  `recall` takes `$subject_id` too: both search halves only return that subject's concepts
  (the prerequisite walk then cannot leave the subject); omitted, recall searches every
  subject, so cross-subject recall still works. The MCP tools accept a `subject` filter
  (exact subject id, else normalised name; unknown is `unknown_subject`, empty is
  `invalid_input`) on `next_to_study`, `due_for_review`, `at_risk`, `progress` and `recall`;
  `list_subjects` reports each subject's live `concepts` and `mastered` counts (subjects
  with only retired concepts still appear, at zero).
- **Migration.** `schema::apply` (every writable open) runs `graph::migrate_subjects`: when
  a store has concepts but no `Subject` nodes, it creates one subject named from the
  material of the earliest-created concept that has one (ties by concept id, then material
  title and id; else `First subject`) and links *every* concept, live or retired, to it. It
  is idempotent (a store with any subject is left alone) and additive-only, so the schema
  version stays 5. Read-only opens (`schema::open_read_only`, the Relate CLI contexts, the
  committed `samples/algebra.rl`) write nothing and simply see no subjects: every
  subject-aware read uses `OPTIONAL MATCH` and treats the missing subject as `None`, with
  the spread fallback above. The sample guide served by the dashboard is a writable copy, so
  its copy migrates. Caveat: a concept written outside Keystone's write paths (raw Cypher)
  into a store that already has subjects is not auto-linked — it stays subject-less (out of
  filtered queues and counts, in All-subjects views only, spread measured store-wide) until
  it is re-added through `add_concepts`, which links it (unless that call is refused for an
  omitted subject with several subjects present).

## Concept-graph writes

`src/graph.rs` is the write path for concepts and prerequisites, and the only code that runs
`create_requires` or `delete_requires` (a test fails if any other file under `src/` names them),
so no edge change skips the recompute. Every call is one Relate transaction (`Connection::begin`
/ `commit`) holding a bump of the `GraphClock`, the change **and** the dependents recompute, so a
refusal or a failure anywhere (a guard, a statement, the recompute's own write) rolls everything
back: no half-added batch, no stale `dependents`. Reads inside the transaction see its uncommitted
writes, which is what lets the recompute count the new edges.

**Concurrent changes.** Relate's snapshot isolation refuses two transactions only when they write
the same node or relationship. Without the clock, two changes on different concepts both commit,
each checked and recomputed on a snapshot without the other's edge. Verified with two connections:
A adds x->y while B adds y->z, both commit and z is stored with 1 dependent instead of 2; A adds
u->v while B adds v->u, both commit and a 2-cycle is stored. With the clock bumped first, the
second commit fails with `relate::Error::Conflict`:

- **Own transaction** (none open on the connection): the whole change is retried on a fresh
  snapshot, up to `graph::MAX_ATTEMPTS` (5) attempts with a short jittered exponential backoff
  between them (`graph::conflict_backoff`, shared by every retrying write), then returned as
  `Error::GraphConflict`. On
  the retry the second change sees the first one's edge: its count includes it, or its cycle check
  refuses it.
- **Joined** (the caller already has a transaction open): the change runs inside it and the caller
  commits, so a conflict surfaces at the caller's `commit` for the caller to retry.

**A joined call that fails rolls back the caller's whole transaction.** Its earlier writes (and
the caller's own) are already in that transaction and cannot be undone alone, and committing them
would persist half a batch. So the call rolls the transaction back and returns
`Error::RolledBack { cause }`; the connection is no longer in a transaction.

| Call | Does |
|---|---|
| `add_concepts(conn, materials, concepts, now)` | Creates the materials, the concepts, their `FROM_MATERIAL` links and their `REQUIRES` edges (prerequisites may be in the same call or already stored), then recomputes. Idempotent: existing concepts, materials and edges are kept. The returned `Added` lists `new_concepts` and `existing_concepts`, `new_edges` and `existing_edges`, and `materials` (each `AddedMaterial { id, title, created }`, with the **stored** title) (from `created` flags returned by `create_concept`, `create_requires` and `create_material`), so the caller can tell what changed. Stored edges a later extraction no longer names are not removed |
| `add_requires(conn, from, to)` | One edge, then recompute |
| `remove_requires(conn, from, to)` | Deletes one edge, then recomputes; `false` (nothing changes) when both concepts exist but the edge does not, `Error::UnknownConcept` when either concept does not exist |
| `unlink_concepts(conn, source, target)` | The tool-facing form of `remove_requires`: removes the edge saying `source` requires `target`, refusing unknown ids and a self-pair (like `link_concepts`); `RELATED_TO` edges are not touched |
| `retire_concept(conn, id, now)` / `retire_impact(conn, id)` | Soft-retires a concept (sets `retired_at`) through the same transaction; `retire_impact` is the read-only dry run with the same dependents/questions/answers and no clock bump. Already retired is an idempotent no-op keeping the first `retired_at` (see Retiring concepts) |
| `restore_concept(conn, id)` | Clears `retired_at` through the same transaction; a concept that is not retired is an idempotent no-op |
| `change(conn, f)` | Any other concept-graph change `f`, then recompute, atomically; `f` may run once per attempt |
| `recompute_dependents(conn)` | The recompute on its own, inside the caller's transaction |

A refused edge is a typed error, worked out after `create_requires` returns no row:
`Error::UnknownConcept(id)`, `Error::SelfRequires(id)`, `Error::ConceptRetired(id)` when either
endpoint is retired, or `Error::Cycle { from, to }`; an unknown material is
`Error::UnknownMaterial(id)`. The cycle check runs over stored edges including retired ones, so
restoring a concept can never recreate a cycle. `update_concept` changes only name and description,
so it never needs a recompute (and may rename a retired concept, e.g. while preparing a restore).

## Dependents

`Concept.dependents` is the number of distinct concepts that transitively require a concept: the
"holds up 6 concepts" of a load-bearing warning, and the node size on the dashboard. It counts the
effective graph only (see Retiring concepts): a retired concept is not counted as a dependent, and
reachability does not pass through one, so retiring a middle concept lowers its prerequisites'
counts. A retired concept's own stored count is left exactly as it was when it was retired
(frozen), and visible only to by-id inspection (`why`, `read_concept`, the dashboard
concept-detail route), never to list or study reads.

**How it is computed.** `recompute_dependents` reads every concept's id and stored count
(`list_dependents`) and every edge (`list_requires`), counts in Rust, and writes back only the
counts that changed, in one `set_dependents` statement (`UNWIND $rows ... SET`). The count is
bitset dynamic programming over a topological order (`graph::count_reachable`): a concept's
dependents are the union of its direct dependents and theirs, one OR of n/64 words per edge.
Nothing enumerates paths, so the dense diamond costs no more than a chain.

**Checking the stored counts.** `queries/audit_dependents.cypher` recounts every concept's
dependents from scratch, independently of the Rust count (a `shortestPath` existence test per
pair of concepts), and returns a row `id, stored, actual` for each concept whose stored count is
wrong: **no rows means every stored count is right**. Judges can run it on any `.rl` in the
`relate` CLI; it takes no parameters. It is O(concepts²) searches, so it is a check, not a hot
path. The tests run it after every scenario, including the diamond and the concurrency tests,
and check that it reports a count corrupted on purpose. It excludes retired concepts as endpoints
but counts reachability over stored edges, so after a middle concept is retired it can disagree
with the effective-graph counts until a restore; the recompute is authoritative there.

**Whole store, every change.** Only the changed edge's target and its prerequisites can change
count, so recomputing just those looks cheaper, but counting them still needs every concept above
them, and the prerequisite and dependents walks to find both sets cost one query per layer. A
one-off experiment compared the two (affected only: prerequisite walk from the edge's target,
dependents walk from that set, the same count and write; Relate 1.5.0 release build, one run on a machine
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

**Layer query, before and after the index seek** (`cargo test --release --test it
concept_graph:: -- --ignored --nocapture`, `bench_layer_query_and_dependents_recompute`):

| Store | 1-id frontier | 100-id frontier | 100-deep walk |
|---|---|---|---|
| chain, 10,000 concepts | 14.4 ms → 0.148 ms | 12.7 ms → 1.0 ms | 1.2 s → 14.1 ms |
| random, 10,000 concepts | 0.891 ms → 0.138 ms | 0.987 ms → 1.5 ms | |
| random, 2,000 concepts | 0.226 ms → 0.099 ms | 0.890 ms → 1.2 ms | |
| random, 200 concepts | 0.107 ms → 0.089 ms | 0.900 ms → 1.2 ms | |

These are Relate 1.6.0 release-build measurements; the old benchmark query now returns `via`
so it can be used by the current walk. The old form scans edges, while the seek cost grows with
the frontier; the seek remains faster for the small frontiers typical of a guide.

The same run measured whole-store recomputation per change at 2.4–2.9 ms for random 200,
18.4–19.4 ms for 2,000, and 107–117 ms for 10,000 concepts. Recomputing and writing every
count at 10,000 concepts took 554 ms for the random graph and 546 ms for the chain.

## Retiring concepts

Retiring is the soft delete for a concept added by mistake (`graph::retire_concept`, the
`remove_concept` tool; `restore_concept` reverses it). It sets `Concept.retired_at` in the usual
graph transaction (graph clock, dependents recompute, conflict retry), so all of a retired
concept's `REQUIRES` edges stop counting at once: dependents are no longer held back by it
(frontier readiness, `study::why` blocking, recall's walk and scores, at-risk and load-bearing
chains), progress and list reads drop it, and the stored `dependents` counts are recomputed over
the effective graph (live concepts and the edges between them). The node, its questions, its
answers and its `MasteryChange` history are kept and nothing dangles; the concept id stays
reserved. Retiring an already-retired concept is an idempotent no-op (the first `retired_at` is
kept), as is restoring a concept that is not retired; an unknown id is `Error::UnknownConcept` in
both. `retire_impact` (the tool's `dry_run`) reports the transitive dependents (ids), question and
answer counts and a load-bearing-style warning when dependents are non-empty, without writing or
bumping the graph clock; a real retire reports the same impact plus `retired_at`. Re-adding a
retired id with `add_concepts` restores it (reported in `Added::restored_concepts` / the tool's
`restored_concepts`, keeping its stored name, description, status and history), which is also how
a batch that re-extracts the same syllabus behaves.

Decisions, in one place:

- **`why` on a retired concept** is not `unknown_concept`: it returns its stored status and
  historical gates with `retired: true` and `retired_at`, and empty prerequisites, blocking and
  chains (a retired concept holds back nothing and is held back by nothing).
- **`get_question` on a retired topic's question still answers**, with `concept_retired: true`;
  the question is out of the study flow simply because its concept never appears there.
- **`submit_answer` to it is refused** (`concept_retired`, nothing recorded), as are
  `add_questions` on it, and any new prerequisite edge, related link or merge touching it. A
  retired topic is out of the study flow, so a stale prompt answered later should not become
  evidence for a topic the student removed; restore the concept first if the answer should count,
  then answer again. Answers recorded before retiring stay in the log and in the concept's
  history (`concept_history`, `why`'s evidence count), but leave the progress/list counts.
  Grading is the one deliberate exception: `grade_free_text` still grades a free-text answer
  recorded before retiring, completing that retained record; model-graded answers never count
  toward mastery or evidence, so it cannot move any rung or visible count.
- **No per-concept hard delete (purge), by decision.** Soft retire plus restore covers every
  student-facing undo, and a purge would have to cascade through questions, answers and the
  `MasteryChange` rows that cite them as evidence, breaking the audit trail `why` and
  `concept_history` rely on. Erasure belongs at the whole-account level: deleting the student's
  store (the account/store deletion work tracked in #32) removes everything at once, retired
  concepts included, with no dangling citations.
- **Export leaves retired concepts out.** `export::without_keys` runs `export_remove_keys` on the
  clone, which now also removes each retired concept with its questions, their answers and its
  mastery history, then recomputes `dependents` over what remains. A shared guide should not
  inherit a topic its owner retired as a mistake; the source store keeps everything.

## Embeddings and search

`src/embed.rs` embeds concepts and searches them (T5.2).

**Model.** `embed::FastEmbedder` runs fastembed's `BAAI/bge-small-en-v1.5` (384 dims) locally on
ONNX Runtime; no API key. The weights are the Xenova ONNX export of the model
(`Xenova/bge-small-en-v1.5`, about 128 MB), downloaded from Hugging Face on first use into `FASTEMBED_CACHE_DIR` (default `.fastembed_cache` in the working directory, or a directory
given to `FastEmbedder::with_cache_dir`); **`HF_HOME`, when set, overrides both**, because
fastembed reads it. ONNX Runtime itself is a static library that the `ort` crate downloads at
build time (`ort-download-binaries`), so the build needs the network once and the binary needs no
runtime library besides `libstdc++`.

**The `Embedder` trait.** `contract()` (model, dim, metric, normalised) and `embed_texts(texts)`.
Callers go through `embed::embed`, which checks one vector per text, the right length, finite
values, and normalises to unit length when the contract says `normalized` (bge already does; the
check makes the contract true for any implementation). `embed::HashEmbedder` is the deterministic
fake for tests: a hashed bag of words (FNV-1a into `dim` buckets), so texts sharing words are
similar, with its own model name `keystone/hashed-words`; `HashEmbedder::with_contract` lets a test
pose as another model.

**The contract is enforced.** Every function that reads or writes vectors first compares the
embedder's contract with the store's Meta node (`embed::check_contract`) and refuses any
difference (model, dimension, metric or normalisation) with `Error::EmbeddingMismatch`, before
the model runs or anything is written. `vector_set_embeddings` repeats the check in Cypher (a
mismatched model writes nothing and is `Error::NotApplied`), and `vector(r.embedding, $dim,
FLOAT32)` fails the statement on a vector of the wrong length.

**The vector index.** Sized from the stored Meta (never the caller's config), cosine. Relate's
`CREATE VECTOR INDEX ... IF NOT EXISTS` matches by name only, so an existing index of another size
would be kept silently; `schema::apply` therefore reads it back (`vector_index_config`) and refuses
a size or metric that differs from Meta (or a missing index) with `Error::VectorIndexMismatch`.
`schema::open_read_only` runs the same check, so a store whose Meta was edited to disagree with
its index fails on open with that error, not later with Relate's
`VectorIndexDimensionalityMismatch` at search time. Relate stores a vector of
the wrong length without error but leaves it out of the index, which is why the write also checks
the length. The search is an exact scan (the stored quantization option does not affect it), with
`score = (1 + cos) / 2`: 1 is the same direction, 0.5 orthogonal.

**What is embedded.** `embed::concept_text(name, description)`: `"{name}: {description}"`, or the
name alone when there is no description, trimmed. No query instruction prefix: the same vectors
serve concept-to-concept similarity (duplicate candidates) and search, and bge-small-en-v1.5 works
without one. The text is stored as `Concept.embedding_text`.

**Embedding on add.** `embed::add_concepts(conn, embedder, materials, concepts, now)` checks the
contract, runs `graph::add_concepts` (which commits), then `embed::sync_embeddings`. The model never
runs inside the graph change's transaction: that transaction holds the `GraphClock` and is retried
up to 5 times on conflict, so inference inside it would make every other graph change conflict
for as long as the model runs, and would be repeated on every retry. The cost is that the graph
change and its vectors are two commits; the result (`AddedConcepts`) carries the graph change and
the sync's own `Result`, so a model failure after the commit is reported, not hidden, and the
concepts are picked up by the next sync.

**Backfill and staleness.** `sync_embeddings` reads every concept's name, description,
`embedding_text` and whether it has a vector (`vector_embedding_state`), and embeds those with no
vector or with `embedding_text` different from `concept_text` now: concepts added through
`graph::add_concepts` alone, and concepts renamed by `update_concept`. Batches of 64, one
`vector_set_embeddings` statement each; a write conflict is retried up to 5 times (outside a
caller's transaction). The write only lands on a concept whose name and description still match
the text embedded, so a rename between the read and the write leaves it stale for the next sync
(`Synced.skipped`), never with a vector of the old text. A second sync with nothing changed embeds
nothing.

**Who triggers a sync.** `embed::add_concepts` and `embed::update_concept` (the `update_concept`
query, then a sync) sync themselves. Anything that writes concepts another way
(`graph::add_concepts` alone, the raw `update_concept` query) leaves them for the next sync.
Until then a renamed concept keeps its old vector (still found by its new words through the
keyword half). The MCP server writes concepts with `graph::add_concepts` and queues a sync on a
background task (`mcp::Syncer`), so no sync runs on a request, and a sync that fails or leaves
concepts stale is retried on a later tick of that task, bounded (`docs/mcp.md`, "Embeddings").

`embed::update_concept` returns `UpdatedConcept { updated, embedded }`: once `updated` is true the
rename has committed, even if the sync after it failed (`embedded` is then the `Err`), so a caller
never reports a committed rename as failed; the next sync repairs the vector.

**Cost of a sync, and its bounds.** Every sync reads one row per concept (name, description,
stored text; never the vectors) and embeds all that need it, 64 per batch and statement. There is
no cap per call: the first sync after many concepts were added without an embedder embeds all of
them in that call, and holds the caller's connection (a `StoreConn`, which pins the store in the
cache) until it is done. At about 4 ms per text in a batch (see Cost), a few hundred concepts take
about a second; a bulk import of thousands should call `sync_embeddings` itself, off the request
path.

**Search.** `embed::search_concepts(conn, embedder, text, limit)` is hybrid: the vector half
(`vector_search_nearest`) and the keyword half over `concept_text` (`vector_search_keyword`), each
fetching `2 x limit` candidates, fused by reciprocal rank (`1 / (60 + rank)` from each half,
ties by id). Relate's own `COMBINE` fusion is behind a preview gate (`RELATE_PREVIEW`, process
wide), so the fusion is in Rust. Each `ConceptHit` carries the fused `score`, the `similarity`
when the vector half found it and the raw BM25 `keyword_score` when the keyword half did, so a
concept with no vector yet is still found by its words. `embed::similar_concepts` is the vector
half alone, ranked by similarity, for duplicate candidates (the spike found true duplicates and
merely related concepts both score about 0.89-0.95, so the caller decides). Both are reads and work
on a read-only store. Bounds: `limit` is capped at 50 (`embed::MAX_RESULTS`), 0 returns nothing;
the text is cut to 1,000 characters; the keyword half gets at most 32 distinct lower-cased words,
with every quote, operator, wildcard, field prefix and parenthesis removed, because Relate's
full-text parser rejects or interprets them (`"x`, `AND`, `name:`, `(` are syntax errors).

**Cost** (one run, this machine, `cargo test --test it embed:: -- --ignored --nocapture`; ONNX Runtime
uses every core): loading the model from the cache about 1.1 s, embedding one short text about
24 ms, 32 texts in one batch about 130 ms. So embed once per process (share the `FastEmbedder`;
it is `Send + Sync`, a mutex serialises calls) and in batches. The vector scan is linear in the
concepts, far below the model's cost at study-guide sizes.

**Tests.** `tests/it/embed.rs` uses `HashEmbedder` except `real_model_embeds_on_add_persists_and_refuses_other_stores`,
which is `#[ignore]` because its first run downloads about 128 MB (into `HF_HOME` if set, else
`FASTEMBED_CACHE_DIR`, else `.fastembed_cache` in the crate directory, which is git-ignored): run
it with `cargo test --test it embed:: -- --ignored`.

## Recall

`src/recall.rs` and `queries/recall.cypher` (T5.3): `recall(conn, embedder, text, limit, depth,
now)` turns what the student says ("confused about rates") into the concepts it is about and the
weak prerequisites under them. It is a read and works on a read-only store.

**One statement.** `queries/recall.cypher` does all of it in Relate, in one query:

1. **Vector half.** `CALL { MATCH (v:Concept) SEARCH v IN (VECTOR INDEX concept_embedding FOR
   vector($embedding, $dim, FLOAT32) LIMIT $candidates) SCORE AS vs ... }`. Relate's score is
   `(1 + cos) / 2`; the query turns it back into the cosine and keeps hits with `cos >
   $floor_cos`, the model's calibrated floor (below). The search is a nearest-k scan, so without a
   floor every concept of a small store would be a "hit", and a real model's cosines are
   anisotropic: bge gives unrelated texts 0.4 to 0.65, so a floor at `cos > 0` would keep nearly
   everything.
2. **Keyword half.** A second searching `CALL` over the full-text index `concept_text`, with the
   search's **content terms** (`recall::content_terms`: `embed::keyword_query`'s plain lower-cased
   words without `recall::STOPWORDS`, so "confused about rates" searches `confused rates`). It is
   skipped (`WITH $terms AS t WITH t WHERE t <> ''`) when there are none (a text of only
   function words, such as "what is it"), because Relate rejects an empty full-text query.
3. **Relevance, absolute.** Each hit gets a signal per half that does not depend on how the other
   hits did:
   - `vector = clamp((cos - floor_cos) / (full_cos - floor_cos), 0, 1)` (`embed::Calibration`),
   - `keyword` = the share of the content terms found as **whole words** in the concept's name or
     description (a regex `\b` test in the query; BM25 is reported but not used, since it is not
     comparable across searches),
   - `relevance = 1 - (1 - vector)(1 - keyword)`: either half can carry a hit, and both add.

   Concepts with `relevance >= recall::MIN_RELEVANCE` (0.1) are the **direct hits**, the best
   `$limit` by relevance, then fused reciprocal rank (`1 / ($rrf_k + rank)` per half,
   `embed::RRF_K` = 60), then id. Each half fetches `2 x limit` candidates
   (`recall::CANDIDATES_PER_RESULT`). So gibberish finds nothing, and a weak match is weak
   however high it ranks among other weak matches.
4. **Walk.** From the direct hits, `REQUIRES` is walked breadth-first, **one layer per `CALL`
   subquery**, four layers in the text, each guarded by `$depth >= k`. A layer is
   `UNWIND frontier AS f MATCH (a:Concept {id: f.id})-[:REQUIRES]->(b:Concept) WHERE NOT b.id IN
   visited`, grouped per `b`, and returns `collect(...)`, so an empty layer is one row with `[]`
   and the statement goes on. `visited` holds every concept reached so far (the hits first), so
   each concept is expanded once, at its shortest depth, and **a cycle cannot loop the walk**. A
   concept reached in one layer from several frontier entries keeps **every** direct hit they
   descend from (`roots`, most relevant first; at most `limit`, since there are no more hits than
   that) and, as `via`, the entry whose best hit ranked first (then the smaller id). A hit that
   reaches it only by a longer path is not among its roots. Direct hits are never re-reported as
   prerequisites.
5. **Structure, prune and rank.** For every candidate, from the graph in the same statement: its
   `status`, its stored `dependents` against `max(dependents)` over the store, and (for the
   candidates that survive the prune) its recent slips, `COUNT { (m:MasteryChange)-[:OF]->(c)
   WHERE m.to = 'slipped' AND m.at >= datetime($now) - duration({days: 30}) }`. The score below,
   `ORDER BY score DESC, depth, id`, `LIMIT $limit`.

Why not `*1..N`: the variable-length form enumerates paths (see Rules for queries), its bound
cannot be a parameter in Relate (below), and a per-layer loop in Rust would be one query per
layer.

**Score.** Every component is in 0..1.

| Part | Definition |
|---|---|
| `vector` | `clamp((cos - floor_cos) / (full_cos - floor_cos), 0, 1)`; 0 when the vector half did not find it |
| `keyword` | share of the content terms in its name or description, as whole words; 0 when the keyword half did not find it |
| `relevance` | `1 - (1 - vector)(1 - keyword)`; **0 for a concept reached only by the walk** |
| `need` | by status: `slipped` 1.0, `due` 0.8, `not_started` 0.7, `seen` 0.6, `practising` 0.35, `mastered` 0 (`recall::status_need`) |
| `slips` | `min(recent_slips, 3) / 3`: slips (`MasteryChange.to = 'slipped'`) in the 30 days before `now` |
| `load` | `dependents / max(dependents in the store)`, 0 when no concept has dependents |
| `structure` | `0.5 need + 0.25 slips + 0.25 load` |
| `anchor` | a hit's own relevance; a walked concept's best root's relevance |
| `score` | `0.5 relevance + 0.5 anchor x structure` |

So weak or slipping concepts count high, a recent slip adds to that, and a concept more concepts
rest on counts higher, but **structure only counts as far as the search is relevant**: a hit's
structure is scaled by its own relevance and a prerequisite's by its root's. A slipped,
load-bearing concept that only weakly matches the text cannot outrank a strong match, and a hit's
prerequisites always score below the hit itself (`0.5 anchor x structure <= 0.5 relevance + 0.5
relevance x structure`). Ties break by depth (shallower first), then id. The results carry every
part (`cosine`, `vector_signal`, `keyword_score`, `matched_terms`, `keyword_signal`, `need`,
`slip_signal`, `load`, `structure`, `relevance`, `anchor`, `score`), so the ranking can be checked
by hand; a test recomputes every score from its parts.

**Calibration** (`embed::Calibration`, chosen per model by the embedder, else by the store's model
name):

| Model | `floor_cos` | `full_cos` | Basis |
|---|---|---|---|
| `BAAI/bge-small-en-v1.5` | 0.66 | 0.82 | measured, below |
| `keystone/hashed-words` (tests) | 0.0 | 0.5 | unrelated texts share no word and are orthogonal; one shared word between a short query and a concept gives about 0.15 to 0.3 |
| any other model | 0.70 | 0.90 | uncalibrated: strict, so it errs towards fewer vector hits (the keyword half still finds concepts by their words) |

bge-small-en-v1.5 was measured with `bge_calibration_with_the_real_model` (`tests/it/recall.rs`,
`#[ignore]`d because it needs the model in the local cache; it never downloads). The set: 20
concepts in four subjects (maths, biology, chemistry, history), each embedded from its name and
description as stored; 20 student search texts, 10 sharing a content word with their concept ("I
don't understand covalent bonds") and 10 paraphrases sharing none ("why is lemon juice sour" for
Acids and bases); 6 gibberish or function-word texts. Cosines of each search text against every
concept:

| Pairs | n | min | p05 | median | p95 | max |
|---|---|---|---|---|---|---|
| true match, shares a word | 10 | 0.707 | 0.707 | 0.814 | 0.884 | 0.884 |
| true match, paraphrase | 10 | 0.527 | 0.527 | 0.752 | 0.802 | 0.802 |
| other concept, same subject | 89 | 0.449 | 0.462 | 0.593 | 0.711 | 0.739 |
| other concept, other subject | 291 | 0.379 | 0.417 | 0.491 | 0.604 | 0.652 |
| gibberish against any concept | 120 | 0.429 | 0.457 | 0.529 | 0.592 | 0.654 |

The floor, 0.66, sits just above the highest gibberish (0.654) and other-subject (0.652) pairs
and below every true match that shares a word (0.707); 8 of the 10 paraphrases clear it (the two
that do not, "sharing a pizza into slices" for Fractions at 0.527 and "why is lemon juice sour"
for Acids, are not found). `full_cos`, 0.82, is the median true match that shares a word, so a
typical match is fully relevant. Neighbours in the same subject can clear the floor (up to 0.739):
they come back as weak hits (relevance at most 0.49) below the true match. The cosine of the right
concept was the highest in 19 of the 20 searches. End to end through the store, every gibberish
text returned nothing and every true match that shares a word was in the top 3 (the test asserts
both).

The test runs as
`env -u HF_HOME FASTEMBED_CACHE_DIR=$HOME/.cache/fastembed cargo test --release --test it
recall::bge_calibration_with_the_real_model -- --ignored --nocapture` (fastembed prefers `HF_HOME` when it is
set; the test looks where fastembed will).

**Cost.** Per call:

- the two index searches, `2 x limit` candidates each;
- the walk: each layer reads the `REQUIRES` edges out of its frontier, and each edge's `NOT b.id
  IN visited` is a scan of a list, so a layer costs `O(edges out of the frontier x |visited|)`;
  over the walk, at worst `O(E x V)` for the reachable subgraph (Relate has no set type to make the
  test constant time);
- `max(dependents)`: one property read per concept in the store;
- every walked concept is looked up by id and given the cheap parts of its score (`need`, `load`);
- **the prune**: the only per-concept graph search, the slip `COUNT`, runs only for candidates
  that can still reach the top `limit`. With the slip part unknown, a score lies in `[lb, lb +
  0.125 anchor]` (`lb` the score with `slips = 0`), so a candidate whose upper bound is below the
  `limit`-th largest lower bound is dropped first. This is exact: it never drops a result.

Measured on a release build (`recall_timing_at_2000_concepts`, `tests/it/recall.rs`, `#[ignore]`d),
Relate 1.6.0, 2,000 concepts with 6 prerequisites each (11,979 `REQUIRES` edges), a tenth of them mastered or
slipped, on a 12-thread desktop, 7 runs each after a warm-up:

| Search | Results (hits) | Median | Min | Max |
|---|---|---|---|---|
| limit 10, depth 2, hash vectors | 10 (8) | 24.1 ms | 23.6 ms | 25.3 ms |
| limit 10, depth 2, keyword only | 10 (8) | 26.2 ms | 25.5 ms | 26.6 ms |
| limit 50, depth 4, hash vectors | 50 (47) | 113.0 ms | 112.1 ms | 115.3 ms |
| limit 50, depth 4, keyword only | 50 (42) | 140.1 ms | 138.2 ms | 147.7 ms |

Fine for a tool call; a guide of tens of thousands of concepts would want a set-valued `visited`
or a per-layer frontier cap.

**Bounds.** `limit` 1 to 50 (`recall::MAX_LIMIT`, default 10): both the direct hits walked from and
the results returned. `depth` 0 to 4 (`recall::MAX_DEPTH`, default 2; the query has four layers,
so a larger value is the same as 4). The text is trimmed and cut to 1,000 characters; the keyword
half gets at most 32 terms.

**Without vectors.** `embedder: None` (`--embedder none`, or the model still loading) runs the
same statement with `$embedding` null: `vector(null, ...)` is null and the vector `SEARCH` finds
nothing, so recall is **keyword plus graph** (`VectorHalf::NoEmbedder`). An embedder of another
model than the store's (`VectorHalf::Mismatch`, its vectors would be in another space) and a model
that fails on the search text (`VectorHalf::Failed`) fall back the same way; the `recall` tool says
which in its `note`. A concept with no vector yet, or a stale one (renamed since it was embedded),
is still found by its words through the keyword half.

### Relate 1.6.0 upgrade checks

A student store created with Relate 1.5.0 reopened under 1.6.0 through `schema::open`: its
schema version 5, embedded concept vector, `Answer`, and `MasteryChange` remained readable.
A 1.5.0-created `auth.rl` with an account and session also opened through `AuthStore::open`;
the session resolved to the expected account. Both fixtures opened without a format migration.
The full-text changes were checked with the T5.3 tests and direct recall searches containing quotes,
`*`, `:`, and parentheses; the input is reduced to content words before full-text search.

The [Relate #1424](https://github.com/relatedb/relate/issues/1424) reproduction was rerun on
1.6.0 in a native release build. Each student has the same 30-concept tree and an index on `Concept(student)`;
the six upstream queries were warmed up, then timed over 50 runs (mean milliseconds). Fixture
creation used collected node references to build the same tree more quickly.

| Students | Nodes | Unbounded OPTIONAL | Bounded OPTIONAL | Plain unbounded MATCH |
|---|---:|---:|---:|---:|
| 50 | 1,500 | 0.72 ms | 0.76 ms | 0.77 ms |
| 800 | 24,000 | 0.48 ms | 0.48 ms | 0.45 ms |
| 3,200 | 96,000 | 0.51 ms | 0.47 ms | 0.50 ms |

The all-nodes unbounded OPTIONAL form is flat here. The single-start unbounded OPTIONAL form
measured 0.25, 0.56, and 1.60 ms respectively; the plain single-start variants also took about
1.5 ms at 96,000 nodes. Keystone retains its `*1..12` walk bounds.

### What Relate 1.6.0 lacks (for a Relate report)

The query is one statement, so nothing here blocked it; these are the workarounds it carries.

1. **Vector plus full-text in one `SEARCH` is unsupported.** `COMBINE (...) USING WRRF`
   parses, but 1.6.0 returns ``SemanticError: the `COMBINE` search source is not supported``.
   The old `RELATE_PREVIEW=hybrid-search` gate is no longer recognised; setting it causes an
   invalid-preview error. Per-source scores are therefore unavailable through this form.
   Recall retains two searching `CALL` subqueries in one statement, fused in Cypher.
2. **A variable-length bound cannot be a parameter.**
   `MATCH (c:Concept {id: 'rates'})-[:REQUIRES*1..$depth]->(p) RETURN p.id` fails with
   `syntax error: InvalidParameterUse: a parameter may not be used as a relationship predicate
   outside of CREATE`. (Recall does not walk with `*` anyway, for the path-enumeration cost; the
   layers are unrolled to `recall::MAX_DEPTH` and guarded by `$depth`.)
3. **An empty full-text query is an error, not zero rows.**
   `MATCH (k:Concept) SEARCH k IN (FULLTEXT INDEX concept_text FOR '' LIMIT 5) RETURN k.id` fails
   with `syntax error: Invalid fulltext query '': the query is empty`, so a parameterised search
   must guard the empty case itself (`WITH $terms AS t WITH t WHERE t <> ''` before the `MATCH`).
   By contrast a null vector (`FOR vector(null, $dim, FLOAT32)`) simply finds nothing, which is
   what lets one statement serve both `--embedder none` and a real embedder.

| Call | Does |
|---|---|
| `recall(conn, embedder, text, limit, depth, now)` | `Recall { results, vector, calibration }`: `Recalled` rows best first, each with `why` (`Hit` or `Prerequisite { of, via }`, `of` every root hit), `depth` and every score part; `vector` says whether the vector half ran (`Used`, `NoEmbedder`, `Mismatch`, `Failed`) |
| `content_terms(text)` | The search's content words: the keyword half's query and the keyword signal's denominator |
| `status_need(status)` | The `need` part, as the query computes it |
| `Calibration::for_model(model)`, `Embedder::calibration()` | A model's `floor_cos` and `full_cos` |

## Who can read the answer keys

Keystone never returns a key before the question has been answered: grading happens inside
`submit_answer`, so Rust never reads a key to grade, and the only queries that return one
(`submit_answer`, `record_answer`, `read_question_key`) do so only once an answer is stored. But
the keys are stored in the `.rl` file, so anyone who opens the raw file (for example in the
`relate` CLI) can read them:

| Where the file is | Who can read the keys |
|---|---|
| The committed sample guide | Anyone. It is sample data, meant to be opened in the `relate` CLI |
| A student's own machine (local MCP) | The student, and any local tool with access to the file once `keystone serve` has released its lock. The student would only be cheating themselves; the chat model still can't read a key or misreport an answer through MCP |
| A guide handed to a tutor or classmate | The recipient, for every question, including ones they haven't answered yet |
| The server, in HTTP mode with many students | Only whoever can read the server's data directory. Clients see only the named queries |
| The hosted server (public mode) | The operator, and anyone who gets the host's disk or backups. Students see only their own data through MCP and the dashboard |

The rule that a key is never returned covers what Keystone serves. It does not cover access to the
file itself.

### Hosted threat model

Public mode (`docs/mcp.md`, *Hosted*) puts the same stores on the internet. Next to the local
model above:

| Who | Can | Cannot |
|---|---|---|
| Anyone on the internet | Read the OAuth metadata and `/healthz` (the commit); register clients and start sign-ins, within per-address rate limits and caps (*Abuse limits* in `docs/mcp.md`). **Without an allowlist, sign in with any GitHub account and so get a store**: sign-up is open, and the server warns at startup | Reach any tool, store or dashboard page without signing in with GitHub; choose a student by URL (`/students/{id}/mcp` is gone); create a store without a GitHub account, or, with an allowlist, without a listed one; fill the flow table or the client registry so that others cannot sign in (a flood from one address evicts only its own flows) |
| A signed-in student | Use the tools and dashboard on their own store `gh-<GitHub id>` | Reach another student's store or dashboard (the student comes from the token or session, never from a parameter; other students' API paths are 404); read an answer key before answering, exactly as locally |
| A malicious MCP client (registered with DCR) | Ask a student to sign in to it under any name it likes; the consent page marks that name unverified and shows the full origin it redirects to | Get a token without the student's consent, a code without PKCE, a code sent to an unregistered redirect, or a token for another resource; hide characters in its name (zero-width and bidi are refused); use another account's MCP session (sessions are bound to their account) |
| Someone who steals a token | Use an access token for at most an hour; use a stolen refresh token within 10 s of its owner's rotation (a public client's id is no secret, so the same-client check does not stop this) | Use a stolen refresh token later without the reuse revoking the whole family; use a replayed code without revoking what it produced |
| A web page in the student's browser | Nothing: cookies are `SameSite=Lax` and `__Host-`, state-changing forms check `Origin` and a CSRF token, pages forbid framing | Sign the student in as someone else (the GitHub `state` is tied to a flow cookie) |
| The proxy (Traefik, Cloudflare) | See every request and response in the clear (it terminates TLS), including bearer tokens; set the client address the rate limits use (`--client-ip-header CF-Connecting-IP`). Anyone who can reach the origin around Cloudflare could forge that header, so the origin is reachable only through Cloudflare | Change the issuer, audience or redirects by headers: `X-Forwarded-*` and `Forwarded` are ignored |
| The operator, or anyone with the data directory | Read every student's `.rl` file, answer keys included, and `auth.rl` (accounts: GitHub id and login, client registrations, hashes) | Use anything in `auth.rl` as a credential: only hashes of codes, tokens and sessions are stored. The GitHub client secret is in the environment or a secret file, not on the data volume |

GitHub is trusted for identity: whoever controls a GitHub account controls that student's
Keystone store. Keystone never sees a GitHub password and drops GitHub's token at once, and never
logs GitHub's response bodies (only an error code or a category).

What one GitHub account can make Keystone hold is capped: 20 live grants, 8 MCP sessions and
10 dashboard sessions (a new one ends the oldest), and its sign-ins are rate limited once GitHub
has identified it. What is not bounded yet: the size of one student's store and the number of
stores. With open sign-up (the hosted instance's choice), anyone with GitHub accounts can create
stores and fill them through the tools; per-store and global size caps are T7.2 (#30).

## Schema versions

`SCHEMA_VERSION` is 5, unchanged by retiring concepts: `Concept.retired_at` is an additive,
nullable property, absent on stores written before it existed, and every query treats absent as
null (not retired), so existing `.rl` files open with no migration (a bump would refuse every
existing store, and there is no migration mechanism). Subjects (#59) are the same kind of
change — an additive label and edge, absent on older stores and read as `None` — with one
difference: `schema::apply` backfills them on writable open (see Subjects), so a pre-subject
store gains its single default subject then, while a read-only open leaves the file untouched. Within version 5: version 4 had no `Concept.embedding`, `Concept.embedding_text` or
`concept_embedding` vector index; version 3 kept every key as one `AnswerKey.key` string, had no
`Question.choice_ids` and took `Answer.day` from the caller; version 2 had no `GraphClock`;
version 1 kept the key on `Question` and had no timezone, `day`, `seq` or ladder fields). `schema::apply` reads the Meta node first and fails with `Error::SchemaVersion`,
before changing anything, if the store's version is not exactly this build's: a newer store may
mean things this build does not know, and there is no migration for an older one. `schema::open_read_only(path)`
opens a store without applying anything and returns its Meta, with the same
version check. (The dashboard does not use it: its reads share the serve process's
`StoreManager` through `existing_store` — writable schema applies — and run only read queries.)

## Simulation

`keystone simulate --out PATH [--seed N] [--days D] [--timezone TZ]` (`src/simulate.rs`) writes a
fresh `.rl` holding a seeded, simulated study history and prints a summary. It refuses to
overwrite an existing path and does not create a missing parent directory. The store is built in a
temporary file next to `PATH` and linked into place only on success, so a failed run leaves
nothing and can be retried. Flags may not repeat; a bad value names its flag. It is used to tune
the ladder numbers and to build the sample guide.

- **Only public APIs.** The built-in curriculum (13 algebra concepts, six levels deep, mcq,
  numeric, short-exact and free-text questions) goes in through `graph::add_concepts` and
  `grade::create_question`; every answer through `mastery::submit_and_evaluate`; due reviews
  through `mastery::apply_due_reviews`; the student picks concepts from `study::next_to_study`.
- **Simulated time, one seed.** Event time starts at `2026-09-07T00:00:00Z` and is never read
  from the clock. A SplitMix64 PRNG seeded by `--seed` makes every choice; ids are counters
  (`a00001`, `m00001`). No hash-map order reaches a write.
- **The student.** Per concept a skill (rises with every answer) and a memory stability in days
  (multiplied by 1.9 for practice after a gap of half a day or more, 1.02 inside a day).
  P(right) = guess + (0.96 - guess) * skill * exp(-gap / stability), guess 0.25 for mcq, 0.02
  otherwise. Days are skipped with probability 0.45, plus one holiday of 5 to 9 days. A free-text
  explanation is sometimes written and graded; it never counts.
- **Same seed, same store.** `simulate::canonical_dump` renders the store through the named read
  queries (never keys): Meta fields, concepts with history and evidence, prerequisite edges,
  questions and answers. It leaves out materials, keys, the graph clock and every `created_at`
  (`Meta.created_at` is the wall-clock time the file was created). Two runs with the same seed,
  days and timezone are byte-identical, **on one platform**: the student's `f64::exp` can differ
  by an ulp between math libraries. `SimReport.log` (one line per visit, with the study-order
  explanation) is the other output; a test pins a digest of the dump plus the log.
- **Default run** (seed 27, 56 days) has all six rungs occupied at the end, slips, due reviews
  waiting and passed, and an at-risk warning. `tests/it/simulate.rs` asserts that every rung is
  reached, with a slip and a due review, for the default seed on every `cargo test`. An ignored
  test (`cargo test --test it simulate:: -- --ignored`, four seeds at a time, several CPU-minutes) runs
  seeds 1 to 30, checks each reaches every rung, and looks for one that ends with all six rungs
  occupied and one with an at-risk warning; run it after changing the ladder or the student.
