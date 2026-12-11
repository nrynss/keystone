<script lang="ts">
  import ConceptGraph from "#lib/ConceptGraph.svelte";
  import SchemaDiagram from "#lib/SchemaDiagram.svelte";
  import {
    QUERY_FILE_COUNT,
    RELATE_EXAMPLES,
    SAMPLE_SLICE_CONCEPTS,
    SAMPLE_SLICE_EDGES,
    SAMPLE_SLICE_HIGHLIGHTED_EDGES,
    SAMPLE_SLICE_HIGHLIGHTED_NODES,
    UPSTREAM_ISSUES
  } from "#lib/relate.ts";
</script>

<svelte:head>
  <title>Built on Relate — Keystone</title>
</svelte:head>

<h1>Built on Relate</h1>
<p class="lede">
  How the graph is Keystone's backbone: the whole study record — topics, questions, answers and
  mastery — lives in one embedded Relate file per student, and the questions Keystone must answer
  are walks on that graph.
</p>

  <div class="slice-frame">
    <ConceptGraph
      concepts={SAMPLE_SLICE_CONCEPTS}
      edges={SAMPLE_SLICE_EDGES}
      riskIds={[]}
      student="ann"
      selected={null}
      interactive={false}
      highlightedNodeIds={SAMPLE_SLICE_HIGHLIGHTED_NODES}
      highlightedEdgeKeys={SAMPLE_SLICE_HIGHLIGHTED_EDGES}
    />
  </div>

<section id="thesis" aria-labelledby="thesis-h">
  <h2 id="thesis-h">The study record is a graph</h2>
  <p>
    A study record is not a list of topics with a score attached. Topics rest on topics:
    Percentages rests on Ratios, Ratios rests on Fractions, and Fractions rests on Arithmetic.
    Questions test topics, and answers move a topic's mastery. That is a graph — concepts as
    nodes, “rests on” as edges, questions and answers attached to the topics they are evidence
    for — and Keystone stores it as one.
  </p>
  <p>
    Each student has one embedded Relate file (a <span class="num">.rl</span> file); the file is
    the student, and there is no student column in it. The record, the queries that read and
    update it, and the search over it travel together in that one takeaway file: copy the file
    and you have the whole guide, openable in the Relate CLI. Keystone embeds Relate 1.6 in Rust;
    there is no graph server to run.
  </p>
</section>

<section id="drawn" aria-labelledby="drawn-h">
  <h2 id="drawn-h">The graph, drawn</h2>
  <p>
    The store's nodes and relationships, from <span class="num">docs/graph-model.md</span>. Six
    node kinds hold the study data and are drawn; three bookkeeping/key kinds are named but not
    drawn.
  </p>
  <SchemaDiagram />
  <!-- svelte-ignore a11y_no_noninteractive_tabindex: the labelled region is keyboard-scrollable -->
  <div class="table-wrap" role="region" aria-label="Scrollable relationship table" tabindex="0">
    <table class="edges">
      <thead>
        <tr><th scope="col">Relationship</th><th scope="col">Meaning</th><th scope="col">Drawn?</th></tr>
      </thead>
      <tbody>
        <tr><td class="num">Concept -REQUIRES-&gt; Concept</td><td>The target is a prerequisite of the source: the source rests on it.</td><td>Yes (self-loop)</td></tr>
        <tr><td class="num">Question -TESTS-&gt; Concept</td><td>The question is evidence for that concept.</td><td>Yes</td></tr>
        <tr><td class="num">Question -HAS_KEY-&gt; AnswerKey</td><td>The question's fixed answer key.</td><td>No — AnswerKey is not drawn</td></tr>
        <tr><td class="num">Answer -ANSWERS-&gt; Question</td><td>An answer to that question.</td><td>Yes</td></tr>
        <tr><td class="num">MasteryChange -OF-&gt; Concept</td><td>The concept whose status changed.</td><td>Yes (“of”)</td></tr>
        <tr><td class="num">MasteryChange -EVIDENCE-&gt; Answer</td><td>The answers that caused the change.</td><td>Yes</td></tr>
        <tr><td class="num">Concept -FROM_MATERIAL-&gt; Material</td><td>The concept was extracted from that material.</td><td>Yes</td></tr>
        <tr><td class="num">Concept -IN_SUBJECT-&gt; Subject</td><td>The one subject the concept belongs to.</td><td>Yes</td></tr>
        <tr><td class="num">Concept -RELATED_TO-&gt; Concept</td><td>An explicit association between concepts, with no study effect.</td><td>No</td></tr>
      </tbody>
    </table>
  </div>
  <p>
    Next to the schema, a slice of the sample guide's real prerequisite graph — the same topics
    the landing page draws, from <span class="num">samples/algebra.rl</span>:
  </p>
  <p class="small">
    The highlighted path: Percentages rests on Ratios rests on Fractions. Percentages also
    requires Decimals — that edge is present but dimmed, off the highlighted path — and Decimals
    rests on Fractions too. All four are mastered in the sample; Fractions is needed afterwards
    by 9 topics, Ratios by 5, Decimals by 2 and Percentages by 1.
  </p>
</section>

<section id="questions" aria-labelledby="questions-h">
  <h2 id="questions-h">Questions only a graph answers well</h2>
  <p>
    Five questions a student can ask in chat, each answered by a named query in
    <span class="num">queries/</span>. Excerpts are verbatim from the query files (a
    <span class="num">// …</span> line marks lines left out). Every return below was measured on a
    read-only copy of <span class="num">samples/algebra.rl</span> through Keystone's own read
    APIs, at the sample's last answer, 2026-11-01T15:49:41Z — the names, counts and timestamps
    are the sample's.
  </p>
  {#each RELATE_EXAMPLES as example (example.id)}
    <h3>“{example.question}”</h3>
    <p class="num query-name">queries/{example.queryFile}</p>
    <pre class="num snippet">{example.excerptLines.join("\n")}</pre>
    <p>On the sample guide:</p>
    <ul class="measured">
      {#each example.result as line (line.slice(0, 32))}
        <li>{line}</li>
      {/each}
    </ul>
  {/each}
  <p class="small">
    Two of these run a named query inside a Rust read: <span class="num">study::why</span>
    (<span class="num">src/study.rs</span>) runs <span class="num">why.cypher</span> for the core
    state, then walks prerequisites layer by layer to add the mastery gates and the blocking
    chains; <span class="num">study::at_risk</span> walks dependents the same way, with no depth
    cap, where the excerpted CLI query is bounded to depth 12. On the sample both forms return
    the same Linear functions row.
  </p>
</section>

<section id="uses" aria-labelledby="uses-h">
  <h2 id="uses-h">How Keystone uses Relate</h2>
  <ul class="features">
    <li>
      <strong>Embedded, single-file.</strong> One <span class="num">.rl</span> file per student
      (<span class="num">src/store.rs</span>, <span class="num">StoreManager</span>). The
      dashboard shares the serve process's <span class="num">StoreManager</span>: its handlers
      reach a student's store through <span class="num">existing_store</span>, which checks for a
      regular <span class="num">.rl</span> file first (a symlink does not count) and does not
      intentionally create a store, and they run only read queries on it. Writes go through the
      manager's writable open, which applies the schema (<span class="num">schema::open</span>/<span
        class="num">apply</span
      >, <span class="num">src/schema.rs</span>). A separate read-only open
      (<span class="num">schema::open_read_only</span>) opens a store without applying anything;
      Keystone's read paths are written to work on it, and the integration tests exercise them
      that way.
      Anyone can inspect a file directly with the Relate CLI, for example:
      <pre class="num snippet">relate query --read-only --database samples/algebra.rl "MATCH (c:Concept) RETURN count(*) AS concepts"</pre>
    </li>
    <li>
      <strong>Transactions.</strong> Grading an answer and updating mastery commit together
      (<span class="num">mastery::submit_and_evaluate</span>, <span class="num">src/mastery.rs</span>):
      the answer is never stored without the mastery evaluation it triggers, or vice versa.
      Every concept-graph change bumps the <span class="num">GraphClock</span> node first, inside
      its own transaction (<span class="num">graph::change</span>, <span class="num">src/graph.rs</span>),
      so two overlapping graph changes write the same node, the second conflicts, and it retries
      on a fresh snapshot (<span class="num">graph::conflict_backoff</span>, up to 5 attempts).
    </li>
    <li>
      <strong>Vector and full-text search on the same nodes, in one statement.</strong>
      <span class="num">recall.cypher</span> searches the vector index
      <span class="num">concept_embedding</span> on <span class="num">Concept.embedding</span>
      (<span class="num">queries/vector_concept_index.cypher</span>) and the full-text index
      <span class="num">concept_text</span> on <span class="num">Concept.name</span> and
      <span class="num">description</span> (<span class="num">queries/schema_concept_fulltext.cypher</span>)
      over the same Concept nodes, then walks REQUIRES from the hits — the excerpt in the recall
      example above.
    </li>
    <li>
      <strong>Indexes the layer queries seek.</strong> Transitive walks are driven one layer at a
      time, and each layer seeks the <span class="num">Concept.id</span> index:
      <span class="num">UNWIND $frontier AS fid MATCH (c:Concept {'{'}id: fid{'}'})-[:REQUIRES]-&gt;…</span>
      plans as a range-index seek per id, so a layer costs O(frontier) instead of scanning every
      REQUIRES edge (<span class="num">docs/graph-model.md</span>, “Rules for queries”;
      <span class="num">queries/prerequisite_layer.cypher</span>,
      <span class="num">queries/dependent_layer.cypher</span>).
    </li>
    <li>
      <strong>Named, parameterised Cypher.</strong> Keystone keeps {QUERY_FILE_COUNT} named
      queries in <span class="num">queries/</span>, one statement per file, loaded by name from
      Rust (<span class="num">src/queries.rs</span>) and runnable unchanged in the
      <span class="num">relate</span> CLI; a separate <span class="num">auth_queries/</span> set
      holds the sign-in queries. The dashboard's developer toggle (“Show developer details”,
      <span class="num">web/src/lib/StudentDashboard.svelte</span>) shows the query behind each
      panel, so what the page displays can be replayed by hand.
    </li>
    <li>
      <strong>Export without keys.</strong> A copy safe to share, with the answer keys removed
      and grading disabled in it:
      <pre class="num snippet">keystone export --without-keys samples/algebra.rl algebra-without-keys.rl</pre>
      (<span class="num">src/main.rs</span>; the export keeps topics, questions and the full
      answer history.)
    </li>
  </ul>
</section>

<section id="elsewhere" aria-labelledby="elsewhere-h">
  <h2 id="elsewhere-h">What this would take elsewhere</h2>
  <p>
    The same record is buildable on other stores — nothing here is magic. It is worth seeing
    what each part costs, because the graph-shaped questions above are the daily work, not an
    edge case.
  </p>
  <h3>In a relational database</h3>
  <p>
    Prerequisites are a table, and “everything this topic rests on, transitively” is a recursive
    CTE. This sketch is an illustration of the generic shape, not measured Keystone code:
  </p>
  <pre class="num snippet">WITH RECURSIVE rests_on(concept_id, needs_id, depth) AS (
  SELECT concept_id, needs_id, 1 FROM requires WHERE concept_id = ?
  UNION ALL
  SELECT r.concept_id, r.needs_id, a.depth + 1
  FROM requires r JOIN rests_on a ON r.concept_id = a.needs_id
)
SELECT DISTINCT needs_id FROM rests_on;</pre>
  <p>
    The frontier (“every direct prerequisite mastered”), the evidence chain (answer → question →
    concept → mastery change), and dependents counts are then joins and aggregations across
    several tables, with cycle safety inside the recursion, and the dependents recompute is a
    recursive count per concept on every graph change. Vector and full-text search arrive as
    separate extensions or services, fused in application code.
  </p>
  <h3>In a document store</h3>
  <p>
    Concepts carry prerequisite ids, and every walk is application code fetching documents by id,
    layer by layer — the layer queries above become explicit round trips, and the evidence chain
    is a hand-written join over fetched documents. There is no query language to hand the walk
    to, and no index that joins the halves of it.
  </p>
  <h3>Server-based search vs. the embedded file</h3>
  <p>
    A server offers managed vector and full-text indexes, and Keystone would have to run,
    secure, back up and version it per deployment. The embedded file trades that for one
    takeaway file the student owns outright — at two honest costs. The vector search is an exact
    scan, linear in the number of concepts, which is far below the embedding model's cost at
    study-guide sizes (<span class="num">docs/graph-model.md</span>, “Embeddings and search”)
    but would not be the choice for a very large corpus. And a single file is only as private as
    its copies: anyone who can open the raw file can read its answer keys (the privacy page and
    the keyless export above exist for exactly that).
  </p>
</section>

<section id="measured" aria-labelledby="measured-h">
  <h2 id="measured-h">Measured</h2>
  <p>
    The store benchmark, as reported in the README: one day of simulated algebra history copied
    into an independent store per student; in a single thread each student requests up to three
    study suggestions, then answers a graded question for the first suggestion (every fourth
    student answers wrong), through a <span class="num">StoreManager</span> with capacity 64.
    Timer after fixture creation, latencies include manager lookup and connection creation,
    percentiles are nearest-rank. The README states no date for this run; its machine was Linux
    7.3.7 x86_64, AMD Ryzen 5 3600 (12 logical CPUs), Rust 1.99.1, Btrfs on NVMe, release
    profile, with other activity on the host.
  </p>
  <!-- svelte-ignore a11y_no_noninteractive_tabindex: the labelled region is keyboard-scrollable -->
  <div class="table-wrap" role="region" aria-label="Scrollable benchmark table" tabindex="0">
    <table class="edges">
      <thead>
        <tr>
          <th scope="col">Students</th><th scope="col">Elapsed (s)</th><th scope="col">Pairs/s</th>
          <th scope="col">Next p50 / p95 / p99 (ms)</th><th scope="col">Submit p50 / p95 / p99 (ms)</th>
          <th scope="col">Peak RSS (KiB)</th>
        </tr>
      </thead>
      <tbody>
        <tr><td>1,000</td><td>54.526</td><td>18.34</td><td>45.898 / 65.844 / 93.657</td><td>8.330 / 14.126 / 25.091</td><td>129,536</td></tr>
        <tr><td>5,000</td><td>381.913</td><td>13.09</td><td>66.708 / 111.113 / 159.356</td><td>8.493 / 27.085 / 39.825</td><td>131,348</td></tr>
      </tbody>
    </table>
  </div>
  <p>
    Two graph-maintenance costs from <span class="num">docs/graph-model.md</span> (“Dependents”,
    Relate 1.6.0 release-build measurements in that document): recomputing every concept's
    dependents count on a graph change took 2.4–2.9&nbsp;ms for a random 200-concept store,
    18.4–19.4&nbsp;ms at 2,000 concepts and 107–117&nbsp;ms at 10,000 — a few milliseconds at
    study-guide sizes. The id-index seek above took a 100-deep walk on a 10,000-concept chain
    from 1.2&nbsp;s to 14.1&nbsp;ms. The independent audit
    (<span class="num">queries/audit_dependents.cypher</span>) recounts from scratch in
    O(concepts²) searches, so it is a check, not a hot path; after a concept is retired it can
    disagree with the stored counts until a restore, where the recompute is authoritative.
  </p>
</section>

<section id="upstream" aria-labelledby="upstream-h">
  <h2 id="upstream-h">Working with Relate upstream</h2>
  <p>
    Keystone files what it hits upstream and keeps workarounds local. States and titles below
    were checked against the GitHub API on 2026-12-11.
  </p>
  <!-- svelte-ignore a11y_no_noninteractive_tabindex: the labelled region is keyboard-scrollable -->
  <div class="table-wrap" role="region" aria-label="Scrollable upstream issues table" tabindex="0">
    <table class="edges">
      <thead>
        <tr><th scope="col">Issue</th><th scope="col">State</th><th scope="col">Where it stands</th></tr>
      </thead>
      <tbody>
        {#each UPSTREAM_ISSUES as issue (issue.n)}
          <tr>
            <td><a href={`https://github.com/relatedb/relate/issues/${issue.n}`}>#{issue.n}</a> — {issue.title}</td>
            <td>{issue.state}</td>
            <td>{issue.note}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
  <h3>What Relate 1.6.0 lacks, and the workarounds shipped</h3>
  <p class="small">From <span class="num">docs/graph-model.md</span>, “What Relate 1.6.0 lacks”:</p>
  <ol>
    <li>
      <strong>Vector plus full-text in one SEARCH is unsupported in 1.6.0</strong>
      (<span class="num">COMBINE (…) USING WRRF</span> parses but returns “the COMBINE search
      source is not supported”, and per-source scores are unavailable through it). Workaround:
      recall keeps two searching <span class="num">CALL</span> subqueries in one statement and
      fuses them in Cypher (<span class="num">queries/recall.cypher</span>).
    </li>
    <li>
      <strong>A variable-length bound cannot be a parameter</strong> in 1.6.0
      (<span class="num">*1..$depth</span> is refused). Workaround: recall's walk layers are
      unrolled up to 4 and each guarded by <span class="num">$depth</span>
      (<span class="num">queries/recall.cypher</span>).
    </li>
    <li>
      <strong>An empty full-text query is an error</strong>, not zero rows, in 1.6.0.
      Workaround: the keyword half is guarded by <span class="num">WITH t WHERE t &lt;&gt; ''</span>
      before its MATCH (<span class="num">queries/recall.cypher</span>); a null vector by
      contrast simply finds nothing, which is what lets one statement serve both embedder modes.
    </li>
  </ol>
  <p>
    Separately, Keystone bounds its variable-length walks to <span class="num">*1..12</span> and
    drives transitive walks from Rust one layer at a time, because a single variable-length
    query that lists reachable concepts enumerates paths; the two narrow exemptions, the cycle
    check in <span class="num">queries/create_requires.cypher</span> and
    <span class="num">queries/audit_dependents.cypher</span>, use an unbounded
    <span class="num">shortestPath</span> existence test inside <span class="num">EXISTS</span>
    instead (<span class="num">docs/graph-model.md</span>, “Rules for queries”).
  </p>
</section>

<style>
  p,
  li {
    line-height: 1.6;
    max-width: var(--prose-width);
  }
  .lede {
    font-size: 1.125rem;
    max-width: var(--prose-width);
  }
  .small {
    font-size: 0.85rem;
    color: var(--dim);
  }
  .snippet {
    background: var(--sunken);
    border: 1px solid var(--line-soft);
    border-radius: var(--radius-control);
    padding: 0.75rem;
    overflow-x: auto;
    font-size: 0.82rem;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    max-width: none;
  }
  .query-name {
    color: var(--dim);
    font-size: 0.85rem;
    margin: 1rem 0 0.3rem;
  }
  .slice-frame {
    border: 1px solid var(--line);
    border-radius: var(--radius-panel);
    background: var(--surface);
    padding: 1rem;
    max-width: none;
  }
  .table-wrap {
    overflow-x: auto;
    max-width: 100%;
    margin: 1rem 0;
  }
  .edges {
    border-collapse: collapse;
    width: 100%;
    min-width: 42rem;
    font-size: 0.9rem;
  }
  .edges th,
  .edges td {
    border: 1px solid var(--line-soft);
    padding: 0.5rem 0.65rem;
    text-align: left;
    vertical-align: top;
  }
  .edges th { white-space: nowrap; }
  .table-wrap[aria-label="Scrollable benchmark table"] td { white-space: nowrap; font-variant-numeric: tabular-nums; text-align: right; }
  .table-wrap[aria-label="Scrollable upstream issues table"] td:nth-child(2) { white-space: nowrap; }
  .edges th {
    white-space: nowrap;
    background: var(--raised);
  }
  .edges td.num, .edges tr td:last-child { white-space: nowrap; }
  #measured .edges td { white-space: nowrap; text-align: right; font-variant-numeric: tabular-nums; }
  #upstream .edges tr td:last-child { white-space: normal; }
  .features li,
  .measured li {
    margin-bottom: 0.75rem;
  }
</style>
