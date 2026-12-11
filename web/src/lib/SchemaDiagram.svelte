<script lang="ts">
  /**
   * The store schema (docs/graph-model.md), drawn simply: the six node kinds that hold
   * your study data (Subject joined the drawing with #59), and the edges between them.
   * Three further kinds are not drawn: Meta and GraphClock hold store bookkeeping, and
   * AnswerKey holds one question's answer key (reached only through HAS_KEY, also not
   * drawn; the RELATED_TO links between concepts are not drawn either). Colours are theme
   * tokens only. The same information is in the list under the diagram for anyone who
   * cannot read the drawing.
   */
  const nodes = [
    { id: "material", label: "Material", x: 12, y: 78 },
    { id: "concept", label: "Concept", x: 252, y: 78 },
    { id: "question", label: "Question", x: 492, y: 78 },
    { id: "answer", label: "Answer", x: 732, y: 78 },
    { id: "subject", label: "Subject", x: 252, y: 188 },
    { id: "change", label: "MasteryChange", x: 492, y: 188 }
  ] as const;
  const byId = new Map(nodes.map((n) => [n.id, n]));
  const edges = [
    { from: "concept", to: "material", label: "from material" },
    { from: "concept", to: "concept", label: "requires (prerequisite)" },
    { from: "concept", to: "subject", label: "in subject" },
    { from: "question", to: "concept", label: "tests" },
    { from: "answer", to: "question", label: "answers" },
    { from: "change", to: "concept", label: "of" },
    { from: "change", to: "answer", label: "evidence" }
  ] as const;
  const boxW = 150;
  const boxH = 44;
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex: the region can be scrolled with a keyboard -->
<div class="diagram-scroll" tabindex="0" role="region" aria-label="Store schema diagram">
  <svg viewBox="0 0 894 268" width="894" height="268" role="img" aria-labelledby="schema-title schema-desc">
    <title id="schema-title">One Relate file per student: nodes and edges</title>
    <desc id="schema-desc">
      Material, Concept, Question, Answer, Subject and MasteryChange nodes — the six kinds
      that hold your study data; three further kinds are not drawn: two bookkeeping nodes
      (Meta and GraphClock) and AnswerKey, which holds one question's answer key. A concept
      comes from a material, belongs to a subject and requires other concepts first. A
      question tests a concept. An answer answers a question. A mastery change records a
      status change for a concept, backed by answering evidence.
    </desc>
    {#each edges as edge (edge.label)}
      {@const a = byId.get(edge.from)!}
      {@const b = byId.get(edge.to)!}
      {#if edge.from === edge.to}
        <path d="M {a.x + 30} {a.y} q 45 -42 90 0" fill="none" />
        <text class="edge-label" x={a.x + 75} y={a.y - 30} text-anchor="middle">{edge.label}</text>
      {:else if edge.from === "concept" && edge.to === "subject"}
        <path d="M {a.x + 40} {a.y + boxH} L {b.x + 40} {b.y}" fill="none" />
        <text class="edge-label" x={a.x + 88} y={162} text-anchor="middle">in subject</text>
      {:else if edge.from === "change" && edge.to === "answer"}
        <path d="M {a.x + boxW} {a.y + 22} L {b.x} {b.y + 22}" fill="none" />
        <text class="edge-label" x={700} y={148} text-anchor="middle">evidence</text>
      {:else if edge.from === "change"}
        <path d="M {a.x + 40} {a.y} L {b.x + 40} {b.y + boxH}" fill="none" />
      {:else}
        <path d="M {a.x + boxW} {a.y + 22} L {b.x} {b.y + 22}" fill="none" />
        <text class="edge-label" x={(a.x + b.x + boxW) / 2} y={a.y + 14} text-anchor="middle">{edge.label}</text>
      {/if}
    {/each}
    {#each nodes as node (node.id)}
      <rect x={node.x} y={node.y} width={boxW} height={boxH} rx="8" />
      <text x={node.x + boxW / 2} y={node.y + 28} text-anchor="middle">{node.label}</text>
    {/each}
  </svg>
</div>
<ul class="edge-list">
  <li><span class="num">Material</span> — what a topic came from (a chapter, notes, a syllabus).</li>
  <li><span class="num">Concept</span> — a topic; it <span class="num">requires</span> earlier topics first.</li>
  <li><span class="num">Question</span> — tests one concept; its answer key is held in an <span class="num">AnswerKey</span> node and shown only after an answer.</li>
  <li><span class="num">Answer</span> — answers a question, exactly as given.</li>
  <li><span class="num">Subject</span> — the one subject a concept belongs to (its <span class="num">IN_SUBJECT</span> edge): a course, a language, a topic area.</li>
  <li><span class="num">MasteryChange</span> — a status change for a concept, backed by the answers that caused it (the <span class="num">EVIDENCE</span> edge).</li>
</ul>
<p class="note">Three more node kinds are not drawn: <span class="num">Meta</span> (the store's schema version, embedding contract, time zone and counters) and <span class="num">GraphClock</span> (bumped on every graph change) hold bookkeeping, and <span class="num">AnswerKey</span> holds one question's answer key, reached only through its <span class="num">HAS_KEY</span> edge. The <span class="num">RELATED_TO</span> links between concepts are not drawn either.</p>

<style>
  .diagram-scroll {
    overflow-x: auto;
    border: 1px solid var(--line);
    border-radius: var(--radius-panel);
    background: var(--surface);
    padding: 0.75rem;
  }
  svg {
    display: block;
    max-width: none;
  }
  rect {
    fill: var(--raised);
    stroke: var(--line);
    stroke-width: 1.5;
  }
  path {
    stroke: var(--faint);
    stroke-width: 1.5;
  }
  text {
    fill: var(--text);
    font-size: 15px;
    font-family: var(--font-ui);
  }
  .edge-label {
    fill: var(--dim);
    font-size: 11.5px;
  }
  .edge-list {
    color: var(--dim);
    margin: 0.75rem 0 0;
    padding-left: 1.25rem;
    display: grid;
    gap: 0.3rem;
  }
  .edge-list .num {
    color: var(--text);
  }
  .note {
    color: var(--dim);
    font-size: 0.85rem;
    margin: 0.5rem 0 0;
  }
</style>
