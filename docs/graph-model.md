# Graph model

One Relate single-file store (`.rl`) holds one student's study guide for one subject. There is no
`student` property: the file is the student. The schema is applied on every open
(`schema::apply`); every statement is idempotent, so reopening changes nothing.

Every query lives in `queries/<name>.cypher`, one statement per file, and is loaded by name from
Rust (`keystone::queries::get("<name>")`, or the constant `queries::<NAME>`). The same files run
unchanged in the `relate` CLI.

## Nodes

| Label | Properties | Notes |
|---|---|---|
| `Meta` | `key` (`'keystone'`), `schema_version`, `embedding_model`, `embedding_dim`, `created_at` | One per store. The embedding contract is written when the store is created and never changed; `Meta::check_embedding` refuses a different model |
| `Concept` | `id`, `name`, `description`, `status`, `dependents`, `created_at` | `status` is one of `not_started`, `seen`, `practising`, `mastered`, `slipped`, `due`; new concepts start `not_started` with `dependents` 0 |
| `Question` | `id`, `kind`, `prompt`, `key`, `choices`, `created_at` | `kind` is `mcq`, `numeric`, `short_exact` (graded by Keystone) or `free_text` (model-graded). `key` is fixed at creation and only `read_question_key` returns it |
| `Answer` | `id`, `verbatim`, `correct`, `grader`, `answered_at` | `verbatim` is the student's answer as given. `grader` is `keystone` or `model`; `correct` may be null for ungraded free text. `answered_at` is event time (when the student answered) |
| `MasteryChange` | `id`, `from`, `to`, `at`, `reason` | One per status change; `from` is read from the concept as the change is written |
| `Material` | `id`, `title`, `source`, `added_at` | A syllabus, chapter or notes the concepts came from |

Times are Cypher `datetime` values, passed in as RFC 3339 strings and converted with `datetime($x)`.

## Relationships

| Pattern | Meaning |
|---|---|
| `(:Concept)-[:REQUIRES]->(:Concept)` | The target is a prerequisite of the source. `create_requires` refuses self-loops and cycles |
| `(:Question)-[:TESTS]->(:Concept)` | The question is evidence for that concept |
| `(:Answer)-[:ANSWERS]->(:Question)` | An answer to that question |
| `(:MasteryChange)-[:OF]->(:Concept)` | The concept whose status changed |
| `(:MasteryChange)-[:EVIDENCE]->(:Answer)` | The answers that caused the change (zero or more) |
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

- Every variable-length walk is bounded to `*1..12` (or `*0..12`). Unbounded walks slow down as the
  store grows, and counting over them enumerates paths (see `spike/SPIKE.md`). A test enforces this.
- `dependents` is stored on each concept and recomputed when the concept graph changes, not on every
  answer.
- Writes that create nodes by id use `MERGE … ON CREATE SET` where a retry from the chat should be
  harmless (`create_concept`, `create_material`, `create_requires`, `link_concept_material`), and
  `CREATE` where a repeat is a bug (`create_question`, `record_answer`, `record_mastery_change`),
  so the uniqueness constraint reports it.
